// Stills between events: the store of a camera's stills, the asker that keeps one request in flight for the
// card, the paused gap's still and its steps. Fake fetches, decoder and clock; no picture is made or opened (a still
// here is a numbered stand-in with a size). The fake server counts the requests really outstanding, and a request
// cancelled through its signal stops counting at once, as a browser's fetch does.
import { describe, expect, it } from 'vitest';
import type { Direction } from '../src/lib/sw/api';
import type { PlaybackStatus } from '../src/lib/sw/playback';
import { CameraPlayback, type RecordedLane } from '../src/ui/camera-playback';
import {
  GapStill, MAX_STILL_BLOBS, STILL_ANSWER_WAIT_MS, STILL_EXPIRY_MS, STILL_STEP_WAIT_MS, STILL_TIMES_LIMIT, STILL_TOLERANCE_US,
  STILL_WINDOW_US, StillAsker, StillStore, TimedStillController, nearestStill, neighbourStill, stillAnnouncement, stillAsk, stillChipLabel, stillChipTime, stillFailure,
  stillFetcher, stillFileName, stillSavedText, stillStopOf, stillWindowOf, timedGapTargetOf, timedStillFetcher, timedStillListFetcher, timesFetcher,
  type GapStillView, type PausedGap, type StillBitmap, type StillReply, type StillView, type TimesReply,
} from '../src/ui/stills';
import { FakeClock } from './camera-fakes';

const S = 1_000_000;
/** A window's start, far from now. */
const W = 1_800_000_000 * S - (1_800_000_000 * S) % STILL_WINDOW_US;
/** Now, half way through a window. */
const NOW = W + 100 * STILL_WINDOW_US + 300 * S;

/** Lets every pending promise and the blob reads behind the fake decoder finish. */
const settle = async () => { for (let i = 0; i < 6; i++) await new Promise((done) => setTimeout(done, 0)); };

class FakeBitmap implements StillBitmap {
  readonly width = 320;
  readonly height = 180;
  closed = false;
  constructor(readonly timeUs: number) {}
  close() { this.closed = true; }
}

type ServerOptions = {
  hold?: boolean;
  /** The status a `/pictures` request gets instead of times (0: not reached). */
  timesStatus?: () => number | undefined;
  /** The status a still request gets instead of the still. */
  stillStatus?: (atUs: number) => number | undefined;
  serverNowUs?: number;
  /** Decoding waits for this. */
  decoded?: Promise<void>;
};

/** A server's stills at these times; requests answered at once, or held when `hold` is set, until released. */
function server(times: number[], options: ServerOptions = {}) {
  const timesAsked: string[] = [];
  const stillsAsked: number[] = [];
  const aborted: string[] = [];
  let held: { label: string; go: () => void }[] = [];
  const counts = { open: 0, most: 0 };
  const later = <T>(label: string, signal: AbortSignal, value: () => T): Promise<T> => {
    counts.open++;
    counts.most = Math.max(counts.most, counts.open);
    return new Promise<T>((resolve, reject) => {
      const entry = {
        label,
        go: () => {
          signal.removeEventListener('abort', onAbort);
          counts.open--;
          resolve(value());
        },
      };
      const onAbort = () => {
        held = held.filter((h) => h !== entry);
        aborted.push(label);
        counts.open--;
        reject(new DOMException('cancelled', 'AbortError'));
      };
      signal.addEventListener('abort', onAbort, { once: true });
      if (options.hold) held.push(entry);
      else queueMicrotask(() => { if (!signal.aborted) entry.go(); });
    });
  };
  const clock = new FakeClock();
  const bitmaps: FakeBitmap[] = [];
  const store = new StillStore({
    clock,
    serverNowUs: () => options.serverNowUs ?? NOW,
    times: (start, end, limit, signal) => {
      const label = `${(start - W) / S}..${(end - W) / S}`;
      timesAsked.push(label);
      return later(`times ${label}`, signal, (): TimesReply => {
        const status = options.timesStatus?.();
        return status !== undefined ? { ok: false, status } : { ok: true, times: times.filter((t) => t >= start && t < end).slice(0, limit) };
      });
    },
    still: (at, signal) => {
      stillsAsked.push(at);
      return later(`still ${(at - W) / S}`, signal, (): StillReply => {
        const status = options.stillStatus?.(at);
        if (status !== undefined) return { ok: false, status };
        return times.includes(at) ? { ok: true, blob: new Blob([String(at)], { type: 'image/webp' }), pictureUs: at } : { ok: false, status: 404 };
      });
    },
    decode: async (blob) => {
      await options.decoded;
      const bitmap = new FakeBitmap(Number(await blob.text()));
      bitmaps.push(bitmap);
      return bitmap;
    },
  });
  /** Answers every request held so far, in the order asked, and those they lead to. */
  const release = async () => {
    await settle();
    while (held.length) {
      held.shift()!.go();
      await settle();
    }
  };
  /** Answers only the first request held. */
  const releaseOne = async () => {
    await settle();
    held.shift()?.go();
    await settle();
  };
  return { store, clock, timesAsked, stillsAsked, aborted, bitmaps, release, releaseOne, counts, get held() { return held; } };
}

/** Stills every 10 s from `from` for `count`. */
const every10 = (from: number, count: number) => Array.from({ length: count }, (_, i) => from + i * 10 * S);
const signal = () => new AbortController().signal;

describe('matching a time to a still', () => {
  const times = [W + 10 * S, W + 20 * S, W + 30 * S, W + 60 * S];

  it('finds the nearest still within the tolerance and inside the gap, the earlier on ties', () => {
    expect(nearestStill(times, stillAsk(W + 22 * S, null))).toBe(W + 20 * S);
    expect(nearestStill(times, stillAsk(W + 25 * S, null))).toBe(W + 20 * S);
    // 45 s is 15 s from both 30 s and 60 s: the earlier.
    expect(nearestStill(times, stillAsk(W + 45 * S, null))).toBe(W + 30 * S);
    // Nothing within 15 s.
    expect(nearestStill([W + 10 * S], stillAsk(W + 26 * S, null))).toBeNull();
    // The gap starts at 25 s: the still at 20 s is in footage, so the one at 30 s is the gap's.
    expect(nearestStill(times, stillAsk(W + 26 * S, { startUs: W + 25 * S, endUs: W + 50 * S }))).toBe(W + 30 * S);
    // The gap ends at 28 s (footage from there): no still of the gap is near 27 s but the one at 20 s.
    expect(nearestStill(times, stillAsk(W + 27 * S, { startUs: W + 15 * S, endUs: W + 28 * S }))).toBe(W + 20 * S);
    expect(stillAsk(W, null)).toEqual({ atUs: W, loUs: W - STILL_TOLERANCE_US, hiUs: W + STILL_TOLERANCE_US + 1 });
  });

  it('finds the still before or after a time, inside the bounds', () => {
    expect(neighbourStill(times, W + 20 * S, 'forward', W, W + 100 * S)).toBe(W + 30 * S);
    expect(neighbourStill(times, W + 20 * S, 'backward', W, W + 100 * S)).toBe(W + 10 * S);
    expect(neighbourStill(times, W + 10 * S, 'backward', W, W + 100 * S)).toBeNull();
    expect(neighbourStill(times, W + 30 * S, 'forward', W, W + 50 * S)).toBeNull();
    expect(stillWindowOf(W + STILL_WINDOW_US - 1)).toBe(W);
    expect(stillWindowOf(W + STILL_WINDOW_US)).toBe(W + STILL_WINDOW_US);
  });

  it('takes 401, 403, 404 and other refusals as final, and not being reached, 408, 429 and 5xx as for now', () => {
    for (const status of [401, 403, 404, 400, 410]) expect(stillFailure(status)).toBe('final');
    for (const status of [0, 408, 429, 500, 502, 503]) expect(stillFailure(status)).toBe('transient');
  });

  it('words a still’s file, toast and announcement with the still’s own time', () => {
    const at = Date.UTC(2026, 11, 15, 11, 43, 10) * 1000 + 250_000;
    expect(stillFileName('Front porch', at, 'UTC', 'image/webp')).toBe('Front porch 2026-12-15 11-43-10.webp');
    expect(stillFileName('Front porch', at, 'UTC', 'image/jpeg')).toBe('Front porch 2026-12-15 11-43-10.jpg');
    expect(stillSavedText(at, 320, 'UTC')).toBe('Saved a still from 11:43:10 · 320 px');
    expect(stillAnnouncement(at, 'UTC')).toBe('Still from 11:43:10, no video here');
    expect(stillChipLabel('preview')).toBe('Small still');
    expect(stillChipLabel('timed')).toBe('Still');
  });
});

describe('the fetchers', () => {
  const answer = (status: number, headers: Record<string, string> = {}) => new Response(status === 200 ? 'x' : null, { status, headers });

  it('takes a still’s time from X-Picture-Us, and an answer without it as an error, never as 0', async () => {
    let reply: Response | null = answer(200, { 'X-Picture-Us': String(W) });
    const seen: { id: string; atUs: number; signal?: AbortSignal }[] = [];
    const client = {
      pictureTimes: async () => ({ ok: true as const, value: { times_us: [W] } }),
      pictureAt: async (id: string, atUs: number, s?: AbortSignal) => { seen.push({ id, atUs, signal: s }); return reply; },
    };
    const fetch = stillFetcher(client, 'cam');
    const sig = signal();
    expect(await fetch(W, sig)).toMatchObject({ ok: true, pictureUs: W });
    expect(seen).toEqual([{ id: 'cam', atUs: W, signal: sig }]);
    reply = answer(200);
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 502 });
    reply = answer(200, { 'X-Picture-Us': 'soon' });
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 502 });
    reply = answer(403);
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 403 });
    reply = null;
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 0 });
    // A body not used (a refusal, or no X-Picture-Us) is cancelled rather than left downloading.
    const cancelled: string[] = [];
    const body = (name: string) => new ReadableStream({ cancel() { cancelled.push(name); } });
    reply = new Response(body('refused'), { status: 503 });
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 503 });
    reply = new Response(body('no time'), { status: 200 });
    expect(await fetch(W, sig)).toEqual({ ok: false, status: 502 });
    await settle();
    expect(cancelled).toEqual(['refused', 'no time']);
  });

  it('lists times through the client with the signal, and passes its status on', async () => {
    const asked: unknown[] = [];
    let result: { ok: true; value: { times_us: number[] } } | { ok: false; status?: number } = { ok: true, value: { times_us: [W, W + S] } };
    const client = {
      pictureTimes: async (id: string, params: unknown, s?: AbortSignal) => { asked.push([id, params, s !== undefined]); return result; },
      pictureAt: async () => null,
    };
    const fetch = timesFetcher(client, 'cam');
    expect(await fetch(W + 0.5, W + STILL_WINDOW_US, 500, signal())).toEqual({ ok: true, times: [W, W + S] });
    expect(asked).toEqual([['cam', { start_us: W, end_us: W + STILL_WINDOW_US, limit: 500 }, true]]);
    result = { ok: false, status: 503 };
    expect(await fetch(W, W + 1, 500, signal())).toEqual({ ok: false, status: 503 });
    result = { ok: false };
    expect(await fetch(W, W + 1, 500, signal())).toEqual({ ok: false, status: 0 });
  });
});

describe('the store of a camera’s stills', () => {
  it('asks for a window of times once, then matches times in it without asking', async () => {
    const s = server(every10(W + 5 * S, 60));
    expect(s.store.resolve(stillAsk(W + 100 * S, null))).toEqual({ kind: 'unknown', windowUs: W });
    await s.store.loadWindow(W);
    await s.store.loadWindow(W);
    expect(s.timesAsked).toEqual(['0..600']);
    expect(s.store.resolve(stillAsk(W + 100 * S, null))).toEqual({ kind: 'still', timeUs: W + 95 * S });
    // An ask reaching into the next window needs that one too.
    expect(s.store.resolve(stillAsk(W + STILL_WINDOW_US - 5 * S, null))).toEqual({ kind: 'unknown', windowUs: W + STILL_WINDOW_US });
  });

  it('pages a window that comes back full, and keeps a window that reached now only for a while', async () => {
    const dense = Array.from({ length: STILL_TIMES_LIMIT + 20 }, (_, i) => W + i * S);
    const s = server(dense);
    await s.store.loadWindow(W);
    // The second page from just after the last time of the first.
    expect(s.timesAsked).toEqual(['0..600', `${STILL_TIMES_LIMIT - 1}.000001..600`]);
    expect(s.store.resolve({ atUs: W + 510 * S, loUs: W + 510 * S, hiUs: W + 510 * S + 1 })).toMatchObject({ kind: 'still', timeUs: W + 510 * S });

    // A window holding now: its answer holds for STILL_EXPIRY_MS, then it is not known until asked again.
    const n = server([NOW - 20 * S]);
    const open = stillWindowOf(NOW);
    await n.store.loadWindow(open);
    n.clock.advance(STILL_EXPIRY_MS - 1);
    expect(n.store.resolve(stillAsk(NOW - 20 * S, null))).toEqual({ kind: 'still', timeUs: NOW - 20 * S });
    n.clock.advance(1);
    expect(n.store.resolve(stillAsk(NOW - 20 * S, null))).toEqual({ kind: 'unknown', windowUs: open });
    // Nothing asked it again by itself.
    expect(n.timesAsked).toHaveLength(1);
  });

  it('counts a window not listed for now as having none until that expires, and a refused one as none for good', async () => {
    let status: number | undefined = 503;
    const s = server(every10(W, 10), { timesStatus: () => status });
    await s.store.loadWindow(W);
    expect(s.store.resolve(stillAsk(W + 20 * S, null))).toEqual({ kind: 'none' });
    // Wanted again before it expires: not asked.
    await s.store.loadWindow(W);
    expect(s.timesAsked).toEqual(['0..600']);
    s.clock.advance(STILL_EXPIRY_MS);
    expect(s.store.resolve(stillAsk(W + 20 * S, null)).kind).toBe('unknown');
    status = 403;
    await s.store.loadWindow(W);
    s.clock.advance(10 * STILL_EXPIRY_MS);
    expect(s.store.resolve(stillAsk(W + 20 * S, null))).toEqual({ kind: 'none' });
    await s.store.loadWindow(W);
    expect(s.timesAsked).toEqual(['0..600', '0..600']);
    // A refusal of a window that reached now holds for good too.
    const n = server([NOW - 20 * S], { timesStatus: () => 404 });
    await n.store.loadWindow(stillWindowOf(NOW));
    n.clock.advance(10 * STILL_EXPIRY_MS);
    await n.store.loadWindow(stillWindowOf(NOW));
    expect(n.timesAsked).toHaveLength(1);
  });

  it('keeps a still’s bytes, so the same still is not asked for twice', async () => {
    const s = server([W + 10 * S, W + 20 * S]);
    const a = await s.store.still(W + 10 * S, signal());
    const b = await s.store.still(W + 10 * S, signal());
    expect(s.stillsAsked).toEqual([W + 10 * S]);
    expect(s.store.stats.hits).toBe(1);
    expect(a).toMatchObject({ kind: 'still', pictureUs: W + 10 * S });
    expect(b.kind === 'still' && a.kind === 'still' && b.bitmap !== a.bitmap).toBe(true);
    expect(MAX_STILL_BLOBS).toBeGreaterThan(0);
  });

  it('keeps a refused still refused for good, and one not given for now until that expires, asking nothing meanwhile', async () => {
    let transient: number | undefined = 503;
    const s = server([W + 10 * S, W + 20 * S], { stillStatus: (at) => at === W + 20 * S ? transient : undefined });
    // 404 (no still at that exact time): none, and never asked again.
    expect(await s.store.still(W + 11 * S, signal())).toEqual({ kind: 'none' });
    s.clock.advance(10 * STILL_EXPIRY_MS);
    expect(await s.store.still(W + 11 * S, signal())).toEqual({ kind: 'none' });
    expect(s.stillsAsked).toEqual([W + 11 * S]);
    // 503: none for now; asked again only once that has expired.
    expect(await s.store.still(W + 20 * S, signal())).toEqual({ kind: 'none' });
    transient = undefined;
    s.clock.advance(STILL_EXPIRY_MS - 1);
    expect(await s.store.still(W + 20 * S, signal())).toEqual({ kind: 'none' });
    expect(s.stillsAsked).toEqual([W + 11 * S, W + 20 * S]);
    s.clock.advance(1);
    expect(await s.store.still(W + 20 * S, signal())).toMatchObject({ kind: 'still', pictureUs: W + 20 * S });
    expect(s.stillsAsked).toEqual([W + 11 * S, W + 20 * S, W + 20 * S]);
  });

  it('counts the HTTP requests really outstanding: a shared listing once, and nothing while an image decodes', async () => {
    let decoded!: () => void;
    const s = server(every10(W, 10), { hold: true, decoded: new Promise((done) => { decoded = done; }) });
    void s.store.loadWindow(W, new AbortController().signal);
    void s.store.loadWindow(W, new AbortController().signal);
    expect(s.store.stats.outstanding).toBe(1);
    expect(s.counts.open).toBe(1);
    await s.release();
    expect(s.store.stats.outstanding).toBe(0);
    const got = s.store.still(W + 20 * S, signal());
    await settle();
    expect(s.store.stats.outstanding).toBe(1);
    await s.releaseOne();
    // The reply is in; the image is decoding: no request outstanding.
    expect(s.counts.open).toBe(0);
    expect(s.store.stats.outstanding).toBe(0);
    decoded();
    expect(await got).toMatchObject({ kind: 'still' });
  });

  it('shares a window’s request, cancels it when the last asker leaves, and stops paging when it goes', async () => {
    const s = server(every10(W, 10), { hold: true });
    const one = new AbortController();
    const two = new AbortController();
    void s.store.loadWindow(W, one.signal);
    void s.store.loadWindow(W, two.signal);
    expect(s.timesAsked).toEqual(['0..600']);
    one.abort();
    expect(s.aborted).toEqual([]);
    two.abort();
    expect(s.aborted).toEqual(['times 0..600']);
    expect(s.counts.open).toBe(0);
    // Not known: asked again when wanted again.
    expect(s.store.resolve(stillAsk(W + 20 * S, null)).kind).toBe('unknown');
    void s.store.loadWindow(W, new AbortController().signal);
    expect(s.timesAsked).toEqual(['0..600', '0..600']);
    s.store.dispose();
    expect(s.counts.open).toBe(0);
    await s.release();
    expect(s.timesAsked.length).toBe(2);
  });
});

describe('the card’s still', () => {
  function asker(times: number[], options: ServerOptions = { hold: true }) {
    const s = server(times, options);
    const views: StillView[] = [];
    const a = new StillAsker(s.store, s.clock, (view) => views.push(view));
    return { ...s, a, views };
  }

  it('answers at once, with no request, where the times say there is no still', async () => {
    const t = asker([W + 10 * S], {});
    await t.store.loadWindow(W);
    t.a.ask(stillAsk(W + 200 * S, null));
    expect(t.views.at(-1)).toEqual({ forUs: W + 200 * S, pictureUs: null, bitmap: null });
    expect(t.stillsAsked).toEqual([]);
    expect(t.a.readout()).toMatchObject({ asked: 0, answered: 1 });
    expect(t.store.stats.outstanding).toBe(0);
  });

  it('keeps one request in flight, coalesces the positions that come meanwhile to the newest, and answers in order', async () => {
    const t = asker(every10(W, 60));
    t.a.ask(stillAsk(W + 100 * S, null));
    // The window first.
    expect(t.store.stats.outstanding).toBe(1);
    for (const at of [101, 102, 103, 140]) t.a.ask(stillAsk(W + at * S, null));
    expect(t.a.readout()).toMatchObject({ coalesced: 3 });
    expect(t.store.stats.outstanding).toBe(1);
    expect(t.timesAsked).toEqual(['0..600']);
    await t.release();
    // Once the window came, the newest position wanted was the one resolved: the still at 140 s, fetched and shown.
    expect(t.stillsAsked).toEqual([W + 140 * S]);
    expect(t.views.map((v) => [(v.forUs! - W) / S, (v.pictureUs! - W) / S])).toEqual([[140, 140]]);
    expect(t.a.readout()).toMatchObject({ answered: 1 });
    expect(t.store.stats.outstanding).toBe(0);
    // Then two more while a still is in flight: the first is answered and shown (with its own time), then the newest.
    t.a.ask(stillAsk(W + 200 * S, null));
    t.a.ask(stillAsk(W + 250 * S, null));
    t.a.ask(stillAsk(W + 300 * S, null));
    expect(t.a.readout()).toMatchObject({ coalesced: 4 });
    expect(t.store.stats.outstanding).toBe(1);
    await t.release();
    expect(t.stillsAsked).toEqual([W + 140 * S, W + 200 * S, W + 300 * S]);
    expect(t.views.map((v) => (v.pictureUs! - W) / S)).toEqual([140, 200, 300]);
    // Each still's bitmap was let go when the next took its place; nothing older came after a newer answer.
    expect(t.bitmaps.map((b) => b.closed)).toEqual([true, true, false]);
    expect(t.counts.most).toBe(1);
  });

  it('answers another time near the still on screen with the same still, asking nothing', async () => {
    const t = asker(every10(W, 60), {});
    t.a.ask(stillAsk(W + 100 * S, null));
    await t.release();
    const shown = t.a.view.bitmap;
    t.a.ask(stillAsk(W + 103 * S, null));
    expect(t.a.view).toEqual({ forUs: W + 103 * S, pictureUs: W + 100 * S, bitmap: shown });
    expect(t.stillsAsked).toEqual([W + 100 * S]);
  });

  it('cancels a request unanswered after the wait before the next starts, so two are never outstanding', async () => {
    const t = asker(every10(W, 60));
    t.a.ask(stillAsk(W + 100 * S, null));
    await t.release();
    t.a.ask(stillAsk(W + 300 * S, null));
    expect(t.counts.open).toBe(1);
    t.a.ask(stillAsk(W + 400 * S, null));
    t.clock.advance(STILL_ANSWER_WAIT_MS);
    // The first was cancelled (and answered none for now), then the newest asked: one outstanding, as the readout says.
    expect(t.aborted).toEqual(['still 300']);
    expect(t.views.at(-1)).toMatchObject({ forUs: W + 300 * S, pictureUs: null });
    expect(t.counts.open).toBe(1);
    await settle();
    expect(t.store.stats.outstanding).toBe(1);
    await t.release();
    expect(t.a.view.pictureUs).toBe(W + 400 * S);
    expect(t.counts.most).toBe(1);
    expect(t.store.stats.outstanding).toBe(0);
  });

  it('cancels what it asked for when the card goes, and closes the still when cleared', async () => {
    const t = asker(every10(W, 60));
    t.a.ask(stillAsk(W + 100 * S, null));
    await t.release();
    const first = t.bitmaps[0];
    t.a.ask(stillAsk(W + 200 * S, null));
    t.a.ask(null);
    expect(t.aborted).toEqual(['still 200']);
    expect(t.counts.open).toBe(0);
    await settle();
    expect(t.store.stats.outstanding).toBe(0);
    expect(t.a.view.pictureUs).toBe(W + 100 * S);
    t.a.clear();
    expect(first.closed).toBe(true);
    expect(t.a.view).toEqual({ forUs: null, pictureUs: null, bitmap: null });
    t.a.ask(stillAsk(W + 100 * S, null));
    await t.release();
    expect(t.a.view.pictureUs).toBe(W + 100 * S);
    expect(t.a.timers).toBe(0);
  });

  it('asks nothing again by itself: a still not given for now is asked again only when wanted after it expired', async () => {
    let status: number | undefined = 503;
    const t = asker(every10(W, 60), { stillStatus: () => status });
    t.a.ask(stillAsk(W + 100 * S, null));
    await t.release();
    expect(t.a.view).toMatchObject({ forUs: W + 100 * S, pictureUs: null });
    status = undefined;
    // The card stays on the same time: nothing is asked, however long, and no timer waits.
    t.clock.advance(2 * STILL_EXPIRY_MS);
    await t.release();
    expect(t.stillsAsked).toEqual([W + 100 * S]);
    expect(t.a.timers).toBe(0);
    // Moved a second, before the answer expired, to a time with the same still: the answer held is used.
    const u = asker(every10(W, 60), { stillStatus: () => (u.clock.now() < STILL_EXPIRY_MS ? 503 : undefined) });
    u.a.ask(stillAsk(W + 100 * S, null));
    await u.release();
    u.clock.advance(1_000);
    u.a.ask(stillAsk(W + 101 * S, null));
    await u.release();
    expect(u.stillsAsked).toEqual([W + 100 * S]);
    expect(u.a.view).toMatchObject({ forUs: W + 101 * S, pictureUs: null });
    // After it expired, the card moving there again asks.
    u.clock.advance(STILL_EXPIRY_MS);
    u.a.ask(stillAsk(W + 102 * S, null));
    await u.release();
    expect(u.stillsAsked).toEqual([W + 100 * S, W + 100 * S]);
    expect(u.a.view.pictureUs).toBe(W + 100 * S);
  });

  it('never asks a refused still again: the card going and coming back to it asks nothing', async () => {
    const f = asker(every10(W, 60), { stillStatus: () => 403 });
    f.a.ask(stillAsk(W + 100 * S, null));
    await f.release();
    f.a.ask(null);
    f.clock.advance(10 * STILL_EXPIRY_MS);
    f.a.ask(stillAsk(W + 100 * S, null));
    await f.release();
    f.a.ask(stillAsk(W + 103 * S, null));
    await f.release();
    expect(f.stillsAsked).toEqual([W + 100 * S]);
    expect(f.a.view).toMatchObject({ forUs: W + 103 * S, pictureUs: null });
    expect(f.a.timers).toBe(0);
  });

  it('asks an open window again when the card comes back to it after its answer expired, and not before', async () => {
    const times = [NOW - 100 * S];
    const t = asker(times, { hold: true, serverNowUs: NOW });
    t.a.ask(stillAsk(NOW - 30 * S, null));
    await t.release();
    expect(t.a.view.pictureUs).toBeNull();
    // A still arrives at the server; the card resting there asks nothing.
    times.push(NOW - 30 * S);
    t.clock.advance(STILL_EXPIRY_MS);
    await t.release();
    expect(t.timesAsked).toHaveLength(1);
    // Gone and back before an answer expires: answered from what is held.
    const u = asker(times, { hold: true, serverNowUs: NOW });
    u.a.ask(stillAsk(NOW - 30 * S, null));
    await u.release();
    u.a.ask(null);
    u.clock.advance(STILL_EXPIRY_MS - 1);
    u.a.ask(stillAsk(NOW - 30 * S, null));
    await u.release();
    expect(u.timesAsked).toHaveLength(1);
    // Gone and back after it expired: asked again, and the new still shown.
    t.a.ask(null);
    t.a.ask(stillAsk(NOW - 30 * S, null));
    await t.release();
    expect(t.timesAsked).toHaveLength(2);
    expect(t.a.view.pictureUs).toBe(NOW - 30 * S);
  });
});

describe('the picture paused in a gap', () => {
  /** A gap from 100 s to 400 s with stills every 10 s from 105 s to 395 s; footage either side has stills too. */
  const times = every10(W + 5 * S, 60);
  const edges = { startUs: W + 100 * S, endUs: W + 400 * S };

  function screen(stillTimes = times, options: ServerOptions = {}, bounds = edges) {
    const s = server(stillTimes, options);
    const shown: GapStillView[] = [];
    const moves: number[] = [];
    const laneSteps: string[] = [];
    let gap: PausedGap = { id: 1, atUs: 0, ...bounds };
    const g = new GapStill(s.store, s.clock, (view) => shown.push(view), (us) => {
      moves.push(us);
      gap = { ...gap, atUs: us };
      g.follow({ kind: 'stop', gap: gap });
    }, (direction) => laneSteps.push(direction));
    /** A new stop in the gap (a seek), unless `id` says it is the same one. */
    const pausedAt = (us: number, id = gap.id + 1) => {
      gap = { id, atUs: us, ...bounds };
      g.follow({ kind: 'stop', gap: gap });
    };
    return { ...s, g, shown, moves, laneSteps, pausedAt, get gap() { return gap; }, get at() { return gap.atUs; } };
  }

  it('shows the still nearest the playhead inside the gap and moves the playhead onto it', async () => {
    const t = screen();
    t.pausedAt(W + 101 * S);
    await t.release();
    // 95 s is nearer but in footage; 105 s is the gap's.
    expect(t.shown.at(-1)?.pictureUs).toBe(W + 105 * S);
    expect(t.moves).toEqual([W + 105 * S]);
    expect(t.at).toBe(W + 105 * S);
    expect(t.g.readout()).toMatchObject({ stopAtUs: W + 101 * S, pictureUs: W + 105 * S });
    // Settled: nothing more asked.
    expect(t.stillsAsked).toEqual([W + 105 * S]);
  });

  it('keeps to the lane’s exact gap: a still just past its end is not shown', async () => {
    const t = screen([W + 120 * S, W + 132 * S], {}, { startUs: W + 100 * S, endUs: W + 130 * S });
    t.pausedAt(W + 129 * S);
    await t.release();
    expect(t.shown.at(-1)?.pictureUs).toBe(W + 120 * S);
    const u = screen([W + 132 * S], {}, { startUs: W + 100 * S, endUs: W + 130 * S });
    u.pausedAt(W + 129 * S);
    await u.release();
    expect(u.g.view).toBeNull();
    expect(u.moves).toEqual([]);
  });

  it('drops a still that lands after another stop in the gap: never drawn, never moving the playhead', async () => {
    const t = screen(times, { hold: true });
    t.pausedAt(W + 201 * S);
    await t.releaseOne();
    // The still at 205 s is on its way; a cluster tap seeks elsewhere in the gap meanwhile.
    expect(t.held.map((h) => h.label)).toEqual(['still 205']);
    t.pausedAt(W + 301 * S);
    expect(t.aborted).toEqual(['still 205']);
    await t.release();
    expect(t.moves).toEqual([W + 305 * S]);
    expect(t.shown.map((v) => v?.pictureUs ?? null)).toEqual([W + 305 * S]);
    // Leaving the gap with a still on its way: it is cancelled and nothing is drawn after.
    t.pausedAt(W + 201 * S);
    t.g.follow({ kind: 'none' });
    await t.release();
    expect(t.shown.at(-1)).toBeNull();
    expect(t.moves).toEqual([W + 305 * S]);
    expect(t.counts.open).toBe(0);
  });

  it('steps from still to still, moving the playhead as each lands, and hands the step back at the gap’s ends', async () => {
    const t = screen();
    t.pausedAt(W + 391 * S);
    await t.release();
    expect(t.at).toBe(W + 395 * S);
    expect(t.g.step('forward')).toBe('none');
    expect(t.g.step('backward')).toBe('moved');
    await t.release();
    expect(t.at).toBe(W + 385 * S);
    expect(t.shown.at(-1)?.pictureUs).toBe(W + 385 * S);
    // Two quick steps go two stills, the second from the first's target.
    t.g.step('backward');
    t.g.step('backward');
    await t.release();
    expect(t.at).toBe(W + 365 * S);
    t.pausedAt(W + 100 * S);
    await t.release();
    expect(t.at).toBe(W + 105 * S);
    expect(t.g.step('backward')).toBe('none');
    expect(t.laneSteps).toEqual([]);
  });

  it('keeps the still on screen until the step’s still is drawn', async () => {
    const t = screen(times, { hold: true });
    t.pausedAt(W + 201 * S);
    await t.release();
    const first = t.bitmaps.at(-1)!;
    t.g.step('forward');
    await settle();
    expect(t.g.view?.pictureUs).toBe(W + 205 * S);
    expect(first.closed).toBe(false);
    await t.release();
    expect(t.g.view?.pictureUs).toBe(W + 215 * S);
    expect(first.closed).toBe(true);
  });

  it('looks on past windows with no stills to the gap’s edge when stepping', async () => {
    // A gap of 40 minutes whose stills are at its start and its end, with two empty windows between.
    const bounds = { startUs: W + 100 * S, endUs: W + 2_400 * S };
    const t = screen([W + 105 * S, W + 2_395 * S], { hold: true }, bounds);
    t.pausedAt(W + 100 * S);
    await t.release();
    expect(t.at).toBe(W + 105 * S);
    expect(t.g.step('forward')).toBe('moved');
    await t.release();
    expect(t.timesAsked).toEqual(['0..600', '600..1200', '1200..1800', '1800..2400']);
    expect(t.at).toBe(W + 2_395 * S);
    expect(t.laneSteps).toEqual([]);
  });

  it('steps the recorded picture once when the list of stills does not come within the wait, or has none that way', async () => {
    const bounds = { startUs: W + 100 * S, endUs: W + 1_400 * S };
    const t = screen([W + 105 * S], { hold: true }, bounds);
    t.pausedAt(W + 100 * S);
    await t.release();
    expect(t.g.step('forward')).toBe('moved');
    // The same stop published again meanwhile (the playhead settling) does not lose the step.
    t.g.follow({ kind: 'stop', gap: { ...t.gap } });
    expect(t.g.readout().stepping).toBe(W + 105 * S);
    // Another press the same way waits with it.
    expect(t.g.step('forward')).toBe('moved');
    t.clock.advance(STILL_STEP_WAIT_MS);
    expect(t.laneSteps).toEqual(['forward']);
    expect(t.aborted).toEqual(['times 600..1200']);
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    expect(t.g.timers).toBe(0);
    await t.release();
    expect(t.laneSteps).toEqual(['forward']);

    // The list comes in time but has nothing that way: one step of the recorded picture.
    const u = screen([W + 105 * S], { hold: true }, bounds);
    u.pausedAt(W + 100 * S);
    await u.release();
    u.g.step('forward');
    await u.release();
    expect(u.laneSteps).toEqual(['forward']);
    expect(u.g.view?.pictureUs).toBe(W + 105 * S);
  });

  it('steps the recorded picture when the step’s still cannot be had', async () => {
    const t = screen(times, { stillStatus: (at) => at === W + 215 * S ? 503 : undefined });
    t.pausedAt(W + 201 * S);
    await t.release();
    expect(t.g.step('forward')).toBe('moved');
    await t.release();
    expect(t.laneSteps).toEqual(['forward']);
    expect(t.g.view?.pictureUs).toBe(W + 205 * S);
  });

  it('lets the still go when play goes on or the playhead leaves the gap', async () => {
    const t = screen();
    t.pausedAt(W + 200 * S);
    await t.release();
    const bitmap = t.bitmaps.at(-1)!;
    t.g.follow({ kind: 'none' });
    expect(t.shown.at(-1)).toBeNull();
    expect(bitmap.closed).toBe(true);
    expect(t.g.timers).toBe(0);
  });

  it('shows nothing where the gap has no still near the playhead; a later stop there asks again once the open window expired', async () => {
    const stillTimes = [W + 5 * S];
    const t = screen(stillTimes, { serverNowUs: W + 500 * S });
    t.pausedAt(W + 200 * S);
    await t.release();
    expect(t.g.view).toBeNull();
    expect(t.g.step('forward')).toBe('none');
    stillTimes.push(W + 202 * S);
    // Nothing asks again by itself.
    t.clock.advance(STILL_EXPIRY_MS);
    await t.release();
    expect(t.timesAsked).toHaveLength(1);
    expect(t.g.timers).toBe(0);
    t.pausedAt(W + 200 * S);
    await t.release();
    expect(t.timesAsked).toHaveLength(2);
    expect(t.g.view?.pictureUs).toBe(W + 202 * S);
  });

  it('gives a step one deadline through the list and the image: past it one recorded step, the still kept meanwhile', async () => {
    const bounds = { startUs: W + 100 * S, endUs: W + 1_400 * S };
    const t = screen([W + 105 * S, W + 700 * S], { hold: true }, bounds);
    t.pausedAt(W + 100 * S);
    await t.release();
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    expect(t.g.step('forward')).toBe('moved');
    // The list comes at 900 ms; the image is then held.
    t.clock.advance(900);
    await t.releaseOne();
    expect(t.held.map((h) => h.label)).toEqual(['still 700']);
    expect(t.laneSteps).toEqual([]);
    t.clock.advance(100);
    expect(t.laneSteps).toEqual(['forward']);
    expect(t.aborted).toEqual(['still 700']);
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    expect(t.g.timers).toBe(0);
    // Nothing more comes of it.
    t.clock.advance(10 * STILL_ANSWER_WAIT_MS);
    await t.release();
    expect(t.laneSteps).toEqual(['forward']);
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
  });
});

/** A recorded lane for the controller: records what it is told, and answers as a test says. */
class TestLane implements RecordedLane {
  readonly range = { start_us: NOW - 30 * 86_400 * S, end_us: NOW + 86_400 * S };
  calls: string[] = [];
  private requests = 0;
  private listener?: (status: PlaybackStatus) => void;
  status: PlaybackStatus = {
    phase: 'paused', displayed: null, target: null, gap: null, gaps: [], error: '', rateQuarters: 4, achieved: 0,
    decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null, positioned: 0, afterPause: null,
  };
  onStatus(listener: (status: PlaybackStatus) => void) {
    this.listener = listener;
    return () => { this.listener = undefined; };
  }
  play() { this.calls.push('play'); }
  pause() { this.calls.push('pause'); }
  shortPause() { this.calls.push('hold'); }
  step(direction: Direction) { this.calls.push(`step ${direction}`); }
  seek(at: number) { this.calls.push(`seek ${(at - W) / S}`); }
  /** The seek at `asked` answered, the picture at `ptsUs` on screen, in the gap [startUs, endUs) when given. */
  sought(asked: number, ptsUs: number, gap?: { startUs: number; endUs: number }) {
    const request = ++this.requests;
    const notice = gap ? { type: 'gap' as const, request, lane: 1, start_us: gap.startUs, end_us: gap.endUs } : null;
    this.status = {
      ...this.status, phase: 'paused', asked, error: '', positioned: this.status.positioned + 1,
      displayed: { ptsUs, sequence: request },
      target: { type: 'positioned', lane: 1, request, target_us: ptsUs, sequence: request, preroll_pictures: 0, precision: 'exact' },
      gap: notice, gaps: notice ? [notice] : [],
    };
    this.listener?.(this.status);
  }
  /** Another picture drawn (a step's). */
  drew(ptsUs: number) {
    this.status = { ...this.status, displayed: { ptsUs, sequence: ++this.requests } };
    this.listener?.(this.status);
  }
}

describe('the still and the controller together', () => {
  /** A gap from 100 s to 400 s, its held picture the last before it; stills every 10 s from 105 s. */
  const edges = { startUs: W + 100 * S, endUs: W + 400 * S };
  const HELD = W + 100 * S - 40_000;

  /** The screen's wiring: the still follows each change of the controller as it happens. */
  function wired(stillTimes = every10(W + 5 * S, 60), bounds = edges) {
    const s = server(stillTimes, { hold: true });
    const shown: GapStillView[] = [];
    const holder: { g?: GapStill } = {};
    const playback = new CameraPlayback({
      clock: s.clock, serverNowUs: () => NOW, turnedLive: () => {}, live: { setInUse: () => {}, stats: () => null },
      changed: (view) => holder.g?.follow(stillStopOf(view, false)),
    });
    const g = new GapStill(s.store, s.clock, (view) => shown.push(view), (us) => playback.moveInGap(us),
      (direction) => playback.step(direction, g.view !== null));
    holder.g = g;
    const lane = new TestLane();
    let attached = false;
    /** A seek to `at` answered inside the gap, the held picture on screen under it. */
    const seekInGap = (at: number) => {
      playback.release(at, null);
      if (!attached) {
        playback.attach(lane);
        attached = true;
      }
      lane.sought(at, HELD, bounds);
    };
    return { ...s, g, shown, playback, lane, seekInGap };
  }

  it('a cluster tap (a jump elsewhere) ends the stop: the still on its way is dropped, never drawn, never moving the playhead', async () => {
    const t = wired();
    t.seekInGap(W + 201 * S);
    await t.releaseOne();
    expect(t.held.map((h) => h.label)).toEqual(['still 205']);
    // The tap: the playhead to the cluster's first event and the picture sought there, as onClusterTap does.
    t.playback.jump(W + 450 * S, null);
    expect(t.aborted).toEqual(['still 205']);
    await t.release();
    expect(t.shown).toEqual([]);
    expect(t.playback.view).toMatchObject({ kind: 'seeking', playheadUs: W + 450 * S });
    expect(t.counts.open).toBe(0);
  });

  it('a seek from a still keeps it, with its time, until the picture taking its place draws', async () => {
    const t = wired();
    t.seekInGap(W + 201 * S);
    await t.release();
    expect(t.g.view?.pictureUs).toBe(W + 205 * S);
    expect(t.playback.view.playheadUs).toBe(W + 205 * S);
    const first = t.bitmaps.at(-1)!;
    // Another time in the same gap: while the seek is under way and its stop settles, the first still stays.
    t.seekInGap(W + 301 * S);
    expect(t.g.view?.pictureUs).toBe(W + 205 * S);
    expect(first.closed).toBe(false);
    expect(t.held.map((h) => h.label)).toEqual(['still 305']);
    await t.release();
    expect(t.g.view?.pictureUs).toBe(W + 305 * S);
    expect(first.closed).toBe(true);
    expect(t.playback.view.playheadUs).toBe(W + 305 * S);
    // To footage: the still stays (handed off) while the seek is under way, and goes when its picture draws.
    t.playback.release(W + 450 * S, null);
    expect(t.g.view?.pictureUs).toBe(W + 305 * S);
    expect(t.g.readout().handoff).toBe(true);
    t.lane.sought(W + 450 * S, W + 450 * S);
    expect(t.g.view).toBeNull();
    expect(t.g.readout().handoff).toBe(false);
  });

  it('a step out of the gap keeps the still and the playhead on it until the step’s picture draws', async () => {
    const t = wired();
    t.seekInGap(W + 101 * S);
    await t.release();
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    // No still before 105 s in the gap: the screen steps the recorded picture, the still on screen.
    expect(t.g.step('backward')).toBe('none');
    t.playback.step('backward', t.g.view !== null);
    expect(t.lane.calls.at(-1)).toBe('step backward');
    expect(t.playback.view).toMatchObject({ kind: 'paused', playheadUs: W + 105 * S });
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    t.lane.drew(HELD - 40_000);
    expect(t.g.view).toBeNull();
    expect(t.playback.view.playheadUs).toBe(HELD - 40_000);
  });

  it('a step past its deadline steps the recorded picture once, and the still stays until that picture draws', async () => {
    const bounds = { startUs: W + 100 * S, endUs: W + 1_400 * S };
    const t = wired([W + 105 * S, W + 700 * S], bounds);
    t.seekInGap(W + 100 * S);
    await t.release();
    expect(t.g.step('forward')).toBe('moved');
    t.clock.advance(900);
    await t.releaseOne();
    t.clock.advance(100);
    expect(t.lane.calls.filter((c) => c.startsWith('step'))).toEqual(['step forward']);
    expect(t.g.view?.pictureUs).toBe(W + 105 * S);
    expect(t.playback.view.playheadUs).toBe(W + 105 * S);
    await t.release();
    t.lane.drew(W + 1_400 * S);
    expect(t.g.view).toBeNull();
    expect(t.lane.calls.filter((c) => c.startsWith('step'))).toEqual(['step forward']);
  });
});

describe('Full-size timed stills on the camera screen', () => {
  class FullFakeBitmap implements StillBitmap {
    readonly width = 1920;
    readonly height = 1080;
    closed = false;
    constructor(readonly timeUs: number) {}
    close() { this.closed = true; }
  }

  const GAP_SPAN = { startUs: W, endUs: W + 200 * S };

  function timedHarness(options: {
    hold?: boolean;
    reply?: (tUs: number) => StillReply;
    hasAny?: boolean;
    maxBlobs?: number;
  } = {}) {
    const asked: number[] = [];
    const aborted: number[] = [];
    const views: (number | null)[] = [];
    const bitmaps: FullFakeBitmap[] = [];
    let held: { tUs: number; go: () => void }[] = [];
    const counts = { open: 0, most: 0 };

    const controller = new TimedStillController({
      maxBlobs: options.maxBlobs,
      list: async () => ({ ok: true, hasAny: options.hasAny ?? true }),
      fetch: (tUs, signal) => {
        asked.push(tUs);
        counts.open++;
        counts.most = Math.max(counts.most, counts.open);
        return new Promise<StillReply>((resolve, reject) => {
          const entry = {
            tUs,
            go: () => {
              signal.removeEventListener('abort', onAbort);
              counts.open--;
              resolve(options.reply ? options.reply(tUs) : { ok: true, blob: new Blob([String(tUs)], { type: 'image/webp' }), pictureUs: tUs });
            },
          };
          const onAbort = () => {
            held = held.filter((h) => h !== entry);
            aborted.push(tUs);
            counts.open--;
            reject(new DOMException('cancelled', 'AbortError'));
          };
          signal.addEventListener('abort', onAbort, { once: true });
          if (options.hold) held.push(entry);
          else queueMicrotask(() => { if (!signal.aborted) entry.go(); });
        });
      },
      decode: async (blob) => {
        const bm = new FullFakeBitmap(Number(await blob.text()));
        bitmaps.push(bm);
        return bm;
      },
      changed: (view) => { views.push(view?.pictureUs ?? null); },
    });

    const releaseOne = async () => {
      await settle();
      held.shift()?.go();
      await settle();
    };
    const release = async () => {
      await settle();
      while (held.length) {
        held.shift()!.go();
        await settle();
      }
    };
    return { controller, asked, aborted, views, bitmaps, counts, release, releaseOne, get held() { return held; } };
  }

  it('adds the still’s time to the chip only when it differs from the playhead by a second or more', () => {
    const at = Date.UTC(2026, 11, 15, 11, 43, 10) * 1000;
    expect(stillChipTime(at, at, 'UTC')).toBeNull();
    expect(stillChipTime(at, at + 999_999, 'UTC')).toBeNull();
    expect(stillChipTime(at, at - 999_999, 'UTC')).toBeNull();
    expect(stillChipTime(at, null, 'UTC')).toBeNull();
    expect(stillChipTime(at, at + 1_000_000, 'UTC')).toBe('11:43:10');
    expect(stillChipTime(at, at - 1_000_000, 'UTC')).toBe('11:43:10');
    expect(stillChipTime(at, at + 5_000_000, 'UTC')).toBe('11:43:10');
  });

  it('never asks for a full-size still while video is playing or live, and distinguishes no drag, drag over a gap, and drag over footage', () => {
    const gapView = { kind: 'gap' as const, gap: { atUs: W + 10 * S, nextUs: W + 60 * S, playing: false, startUs: W, endUs: W + 60 * S, id: 1 }, pictureUs: null, recordedShown: false };
    const pausedView = { kind: 'paused' as const, gap: null, pictureUs: W, recordedShown: true };
    const noDrag = { kind: 'none' as const };
    const dragGap = { kind: 'gap' as const, timeUs: W + 25 * S, startUs: W, endUs: W + 60 * S };
    const dragFootage = { kind: 'footage' as const };

    // No drag in a paused gap follows the paused gap; dragging over footage clears it instead of following the old gap.
    expect(timedGapTargetOf(gapView, false, noDrag, 0)).toEqual({ kind: 'gap', key: 'gap:1:0', targetUs: W + 10 * S, startUs: W, endUs: W + 60 * S, fromScrub: false });
    expect(timedGapTargetOf(gapView, false, dragFootage, 0)).toEqual({ kind: 'none' });
    // Scrubbing in a gap while paused on footage targets the scrub position, marked fromScrub; crossing onto footage clears it.
    expect(timedGapTargetOf(pausedView, false, dragGap, 0))
      .toEqual({ kind: 'gap', key: `scrub:${W + 25 * S}`, targetUs: W + 25 * S, startUs: W, endUs: W + 60 * S, fromScrub: true });
    expect(timedGapTargetOf(pausedView, false, dragFootage, 0)).toEqual({ kind: 'none' });
    // Video playing, following, live, or crossing a gap while playing: never fetches.
    expect(timedGapTargetOf({ kind: 'playing', gap: null, pictureUs: W, recordedShown: true }, false, noDrag, 0)).toEqual({ kind: 'none' });
    expect(timedGapTargetOf({ kind: 'playing', gap: null, pictureUs: W, recordedShown: true }, false, dragGap, 0)).toEqual({ kind: 'none' });
    expect(timedGapTargetOf({ kind: 'following', gap: null, pictureUs: W, recordedShown: true }, false, noDrag, 0)).toEqual({ kind: 'none' });
    expect(timedGapTargetOf({ ...gapView, gap: { ...gapView.gap, playing: true } }, false, noDrag, 0)).toEqual({ kind: 'none' });
    expect(timedGapTargetOf(gapView, true, dragGap, 0)).toEqual({ kind: 'none' });
    // Handoff when seeking or paused on footage with no drag.
    expect(timedGapTargetOf({ kind: 'seeking', gap: null, pictureUs: W, recordedShown: true }, false, noDrag, 0))
      .toEqual({ kind: 'handoff', pictureUs: W, seeking: true });
  });

  it('clears a scrub still immediately on drag over footage or cancelled drag, and restores a paused gap after cancelling a drag onto footage', async () => {
    const h = timedHarness();
    const pausedView = { kind: 'paused' as const, gap: null, pictureUs: W, recordedShown: true };
    const gapView = { kind: 'gap' as const, gap: { atUs: W + 10 * S, nextUs: W + 60 * S, playing: false, startUs: W, endUs: W + 60 * S, id: 1 }, pictureUs: null, recordedShown: false };

    // Case 1: paused on footage -> drag into gap -> still draws -> cancel directly (without release): clears at once.
    h.controller.follow(timedGapTargetOf(pausedView, false, { kind: 'gap', timeUs: W + 25 * S, startUs: W, endUs: W + 60 * S }, 0));
    await settle();
    expect(h.controller.view?.pictureUs).toBe(W + 25 * S);
    h.controller.follow(timedGapTargetOf(pausedView, false, { kind: 'none' }, 0));
    expect(h.controller.view).toBeNull();

    // Case 2: paused on footage -> drag into gap -> cross onto footage while pointer held -> cancel: clears at once and stays clear.
    h.controller.follow(timedGapTargetOf(pausedView, false, { kind: 'gap', timeUs: W + 30 * S, startUs: W, endUs: W + 60 * S }, 0));
    await settle();
    expect(h.controller.view?.pictureUs).toBe(W + 30 * S);
    h.controller.follow(timedGapTargetOf(pausedView, false, { kind: 'footage' }, 0));
    expect(h.controller.view).toBeNull();
    h.controller.follow(timedGapTargetOf(pausedView, false, { kind: 'none' }, 0));
    expect(h.controller.view).toBeNull();

    // Case 3: paused in a gap -> drag onto footage -> clears at once -> cancel drag -> restores the paused gap's still.
    h.controller.follow(timedGapTargetOf(gapView, false, { kind: 'none' }, 0));
    await settle();
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
    h.controller.follow(timedGapTargetOf(gapView, false, { kind: 'footage' }, 0));
    expect(h.controller.view).toBeNull();
    h.controller.follow(timedGapTargetOf(gapView, false, { kind: 'none' }, 0));
    await settle();
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
  });

  it('shows the full-size still when available, keeps preview (null) until loaded, and falls back on 404 and 503', async () => {
    const h = timedHarness({
      hold: true,
      reply: (tUs) => {
        if (tUs === W + 10 * S) return { ok: true, blob: new Blob([String(W + 8 * S)], { type: 'image/webp' }), pictureUs: W + 8 * S };
        if (tUs === W + 20 * S) return { ok: false, status: 404 };
        return { ok: false, status: 503 };
      },
    });
    h.controller.follow({ kind: 'gap', key: 'gap:1:0', targetUs: W + 10 * S, ...GAP_SPAN });
    await settle();
    // Still loading: view stays null so preview stays on screen with no blank flash.
    expect(h.controller.view).toBeNull();
    expect(h.counts.open).toBe(1);
    await h.releaseOne();
    expect(h.controller.view?.pictureUs).toBe(W + 8 * S);
    expect(h.controller.view?.bitmap.width).toBe(1920);
    expect(h.counts.open).toBe(0);

    // 404 keeps the current still while loading, then falls back to preview (null) when 404 arrives.
    h.controller.follow({ kind: 'gap', key: 'gap:2:0', targetUs: W + 20 * S, ...GAP_SPAN });
    expect(h.controller.view?.pictureUs).toBe(W + 8 * S);
    await h.releaseOne();
    expect(h.controller.view).toBeNull();

    // 503 falls back to preview (null).
    h.controller.follow({ kind: 'gap', key: 'gap:3:0', targetUs: W + 30 * S, ...GAP_SPAN });
    await h.releaseOne();
    expect(h.controller.view).toBeNull();
  });

  it('keeps the displayed full-size still on screen while the next uncached target loads, replacing it only on success', async () => {
    const h = timedHarness({
      hold: true,
      reply: (tUs) => ({ ok: true, blob: new Blob([String(tUs)], { type: 'image/webp' }), pictureUs: tUs }),
    });
    h.controller.follow({ kind: 'gap', key: 'scrub:1', targetUs: W + 10 * S, fromScrub: true, ...GAP_SPAN });
    await settle();
    await h.releaseOne();
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
    const firstBitmap = h.bitmaps[0];
    expect(firstBitmap.closed).toBe(false);

    // Move to a second uncached target while its response is held: the first full-size still stays drawn and open.
    h.controller.follow({ kind: 'gap', key: 'scrub:2', targetUs: W + 40 * S, fromScrub: true, ...GAP_SPAN });
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
    expect(firstBitmap.closed).toBe(false);
    expect(h.counts.open).toBe(1);

    // Once the second still arrives and decodes, it replaces the first and closes the first bitmap.
    await h.releaseOne();
    expect(h.controller.view?.pictureUs).toBe(W + 40 * S);
    expect(firstBitmap.closed).toBe(true);
    expect(h.bitmaps[1].closed).toBe(false);
    h.controller.dispose();
    expect(h.bitmaps[1].closed).toBe(true);
  });

  it('fetches at most one at a time, cancels when playhead moves away, caches by still time, and cancels when play starts', async () => {
    const h = timedHarness({
      hold: true,
      reply: (tUs) => ({ ok: true, blob: new Blob([String(W + 10 * S)], { type: 'image/webp' }), pictureUs: W + 10 * S }),
    });
    // Start fetch at 13 s, move playhead to 15 s before it answers: first is cancelled, never two at once.
    h.controller.follow({ kind: 'gap', key: 'scrub:1', targetUs: W + 13 * S, ...GAP_SPAN });
    await settle();
    expect(h.counts.open).toBe(1);
    h.controller.follow({ kind: 'gap', key: 'scrub:2', targetUs: W + 15 * S, ...GAP_SPAN });
    expect(h.aborted).toEqual([W + 13 * S]);
    expect(h.counts.most).toBe(1);
    expect(h.counts.open).toBe(1);
    expect(h.controller.readout().mostInFlight).toBe(1);
    expect(h.controller.readout().inFlight).toBe(1);
    await h.releaseOne();
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
    expect(h.asked).toEqual([W + 13 * S, W + 15 * S]);

    // Returning to the cached still's exact time (W + 10 s) hits the cache with zero network requests.
    h.controller.follow({ kind: 'none' });
    expect(h.controller.view).toBeNull();
    h.controller.follow({ kind: 'gap', key: 'gap:4:0', targetUs: W + 10 * S, ...GAP_SPAN });
    await settle();
    expect(h.controller.view?.pictureUs).toBe(W + 10 * S);
    expect(h.asked).toEqual([W + 13 * S, W + 15 * S]);
    expect(h.controller.readout().hits).toBe(1);

    // Starting play while a fetch is in flight cancels it immediately and clears the still.
    h.controller.follow({ kind: 'gap', key: 'gap:5:0', targetUs: W + 40 * S, ...GAP_SPAN });
    expect(h.counts.open).toBe(1);
    h.controller.follow({ kind: 'none' });
    expect(h.aborted).toContain(W + 40 * S);
    expect(h.counts.open).toBe(0);
    expect(h.controller.view).toBeNull();
  });

  it('serializes decode work so at most one decode runs at once, coalescing moves to the latest and closing late bitmaps on disposal', async () => {
    const started: number[] = [];
    const bitmaps: FullFakeBitmap[] = [];
    let openDecodes = 0;
    let mostOpenDecodes = 0;
    const heldDecodes: { timeUs: number; finish: () => void }[] = [];

    const makeController = () => new TimedStillController({
      list: async () => ({ ok: true, hasAny: true }),
      fetch: async (tUs) => ({ ok: true, blob: new Blob([String(tUs)], { type: 'image/webp' }), pictureUs: tUs }),
      decode: (blob) => new Promise<StillBitmap>((resolve) => {
        void blob.text().then((text) => {
          const timeUs = Number(text);
          started.push(timeUs);
          openDecodes++;
          mostOpenDecodes = Math.max(mostOpenDecodes, openDecodes);
          heldDecodes.push({
            timeUs,
            finish: () => {
              openDecodes--;
              const bm = new FullFakeBitmap(timeUs);
              bitmaps.push(bm);
              resolve(bm);
            },
          });
        });
      }),
      changed: () => {},
    });

    // Five target moves while the first decode is held: at most 1 decode in flight, exactly 2 decodes total (1st & 5th).
    const c1 = makeController();
    for (let i = 1; i <= 5; i++) {
      c1.follow({ kind: 'gap', key: `scrub:${i}`, targetUs: W + i * 10 * S, fromScrub: true, ...GAP_SPAN });
      await settle();
    }
    expect(mostOpenDecodes).toBe(1);
    expect(started).toEqual([W + 10 * S]);
    expect(heldDecodes).toHaveLength(1);

    // Finish the first decode: its stale bitmap is closed and only the 5th (latest) decode starts.
    heldDecodes.shift()!.finish();
    await settle();
    expect(bitmaps[0].closed).toBe(true);
    expect(mostOpenDecodes).toBe(1);
    expect(started).toEqual([W + 10 * S, W + 50 * S]);
    expect(heldDecodes).toHaveLength(1);

    heldDecodes.shift()!.finish();
    await settle();
    expect(bitmaps[1].closed).toBe(false);
    expect(c1.view?.pictureUs).toBe(W + 50 * S);
    c1.dispose();

    // Disposal during a held decode with a pending target: no further decode starts, and the late bitmap is closed.
    started.length = 0;
    bitmaps.length = 0;
    mostOpenDecodes = 0;
    const c2 = makeController();
    c2.follow({ kind: 'gap', key: 'scrub:a', targetUs: W + 100 * S, fromScrub: true, ...GAP_SPAN });
    await settle();
    c2.follow({ kind: 'gap', key: 'scrub:b', targetUs: W + 110 * S, fromScrub: true, ...GAP_SPAN });
    await settle();
    expect(started).toEqual([W + 100 * S]);
    c2.dispose();
    heldDecodes.shift()!.finish();
    await settle();
    expect(started).toEqual([W + 100 * S]);
    expect(bitmaps).toHaveLength(1);
    expect(bitmaps[0].closed).toBe(true);
    expect(c2.view).toBeNull();
  });

  it('asks the list endpoint once per gap, skips nearest on an empty gap across a long drag, and re-asks only when the live end grows', async () => {
    const listed: Array<{ fromUs: number; toUs: number }> = [];
    const asked: number[] = [];
    let hasStills = false;
    let releaseList: (() => void) | null = null;
    const controller = new TimedStillController({
      list: (fromUs, toUs) => {
        listed.push({ fromUs, toUs });
        return new Promise((resolve) => {
          releaseList = () => resolve({ ok: true, hasAny: hasStills });
        });
      },
      fetch: async (tUs) => {
        asked.push(tUs);
        return { ok: true, blob: new Blob([String(tUs)], { type: 'image/webp' }), pictureUs: tUs };
      },
      decode: async (blob) => new FullFakeBitmap(Number(await blob.text())),
      changed: () => {},
    });

    const G0 = W + 100 * S;
    const G1 = W + 200 * S;
    // Long drag across an empty gap while the first list request is in flight: coalesced to 1 list request, 0 nearest.
    for (let i = 1; i <= 6; i++) {
      controller.follow({ kind: 'gap', key: `scrub:${i}`, targetUs: G0 + i * 10 * S, fromScrub: true, startUs: G0, endUs: G1 });
    }
    expect(listed).toEqual([{ fromUs: G0, toUs: G1 }]);
    expect(controller.readout().mostInFlight).toBe(1);
    releaseList!();
    await settle();
    expect(listed).toEqual([{ fromUs: G0, toUs: G1 }]);
    expect(asked).toEqual([]);
    expect(controller.view).toBeNull();

    // Leaving and re-entering the same gap remembers the empty answer (still 1 list request, 0 nearest).
    controller.follow({ kind: 'none' });
    controller.follow({ kind: 'gap', key: 'gap:1:0', targetUs: G0 + 30 * S, fromScrub: false, startUs: G0, endUs: G1 });
    await settle();
    expect(listed).toEqual([{ fromUs: G0, toUs: G1 }]);
    expect(asked).toEqual([]);

    // Gap grows at its live end and now has a still: asks list once more, then fetches nearest and shows it.
    hasStills = true;
    const G2 = W + 260 * S;
    controller.follow({ kind: 'gap', key: 'gap:2:0', targetUs: G0 + 130 * S, fromScrub: false, startUs: G0, endUs: G2 });
    releaseList!();
    await settle();
    expect(listed).toEqual([{ fromUs: G0, toUs: G1 }, { fromUs: G0, toUs: G2 }]);
    expect(asked).toEqual([G0 + 130 * S]);
    expect(controller.view?.pictureUs).toBe(G0 + 130 * S);

    // Moving within the non-empty gap fetches nearest without re-listing.
    controller.follow({ kind: 'gap', key: 'gap:2:1', targetUs: G0 + 140 * S, fromScrub: false, startUs: G0, endUs: G2 });
    await settle();
    expect(listed).toHaveLength(2);
    expect(asked).toEqual([G0 + 130 * S, G0 + 140 * S]);
    controller.dispose();
  });

  it('timedStillFetcher and timedStillListFetcher read headers and list responses', async () => {
    const listReplies = [
      { ok: true as const, value: { items: [] } },
      { ok: true as const, value: { items: [{ time_us: W + 10 * S }] } },
      { ok: false as const, status: 503 },
    ];
    const list = timedStillListFetcher({ timedStills: async () => listReplies.shift()! }, 'cam-1');
    const sig = signal();
    expect(await list(W, W + 60 * S, sig)).toEqual({ ok: true, hasAny: false });
    expect(await list(W, W + 60 * S, sig)).toEqual({ ok: true, hasAny: true });
    expect(await list(W, W + 60 * S, sig)).toEqual({ ok: false, status: 503 });

    const replies: (Response | null)[] = [
      new Response(new Uint8Array([1, 2, 3]), { status: 200, headers: { 'Content-Type': 'image/webp', 'X-Still-Us': String(W + 10 * S) } }),
      new Response(null, { status: 404 }),
      new Response(null, { status: 503 }),
      new Response(new Uint8Array([1]), { status: 200 }),
      null,
    ];
    const fetch = timedStillFetcher({ timedStillNearest: async () => replies.shift() ?? null }, 'cam-1');
    expect(await fetch(W + 12 * S, sig)).toMatchObject({ ok: true, pictureUs: W + 10 * S });
    expect(await fetch(W + 12 * S, sig)).toEqual({ ok: false, status: 404 });
    expect(await fetch(W + 12 * S, sig)).toEqual({ ok: false, status: 503 });
    expect(await fetch(W + 12 * S, sig)).toEqual({ ok: false, status: 502 });
    expect(await fetch(W + 12 * S, sig)).toEqual({ ok: false, status: 0 });
  });
});
