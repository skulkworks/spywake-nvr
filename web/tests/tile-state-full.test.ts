import { describe, expect, it } from 'vitest';
import type { Health, StreamState } from '../src/lib/sw/api';
import { fullStateWords, tileState } from '../src/ui/tile-state';

// 2026-12-13 11:43:20 in Europe/London (UTC in December).
const NOW = Date.UTC(2026, 11, 13, 11, 43, 20);
const ago = (ms: number) => (NOW - ms) * 1000;
const S = 1000, M = 60 * S, H = 60 * M;

function health(main: StreamState, since: number, extra: { last?: number; sub?: StreamState } = {}): Health {
  const stream = (state: StreamState) => ({
    state, since_us: ago(since), reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' },
    ...(extra.last === undefined ? {} : { last_picture_us: ago(extra.last) }),
  });
  return { capabilities: [], streams: { main: stream(main), sub: stream(extra.sub ?? main) } } as unknown as Health;
}

const full = (h: Health | undefined) => fullStateWords({ health: h, now: NOW, timeZone: 'Europe/London' });

describe('the camera screen’s words for each health, laid out for a full screen', () => {
  it.each([
    ['live', health('live', 30 * M), { headline: 'Live', detail: null }],
    ['connecting', health('connecting', 3 * S), { headline: 'Connecting', detail: 'Connecting…' }],
    ['still connecting', health('connecting', 10 * S), { headline: 'Connecting', detail: 'Still connecting…' }],
    // A tile has only its chip for this; the full screen says it in a sentence.
    ['stalled 8 s', health('stalled', 8 * S), { headline: 'Stalled', detail: 'No new picture from the camera for 8s' }],
    // A tile drops " · last 11:31" below 220 px; the full screen always has room for it.
    ['offline, last picture 11:31', health('offline', 11 * M, { last: 12 * M + 20 * S }), { headline: 'Offline · reconnecting', detail: 'No picture since 11:31 (12m 20s).' }],
    ['offline with no picture ever', health('offline', 5 * M), { headline: 'Offline · reconnecting', detail: 'Offline since 11:38 (5m).' }],
    ['offline since yesterday', health('offline', 26 * H, { last: 26 * H }), { headline: 'Offline · reconnecting', detail: 'No picture since 12 Dec 09:43 (1d 2h).' }],
    ['password rejected', health('auth_failed', 3 * M), { headline: 'Offline', detail: 'Camera password rejected' }],
    ['refused', health('refused', 3 * M), { headline: 'Offline', detail: 'Camera refused the connection' }],
    ['unsupported', health('unsupported', 3 * M), { headline: 'Offline', detail: 'Camera stream not supported' }],
    ['disabled (no tile, so no words of its own)', health('disabled', 3 * M), { headline: 'No state yet', detail: null }],
    ['a state this client does not know', health('sleeping' as StreamState, M), { headline: 'No state yet', detail: null }],
  ] as const)('%s', (_, h, expected) => {
    expect(full(h)).toEqual(expected);
  });

  it('with no health: nothing known', () => {
    expect(full(undefined)).toEqual({ headline: 'No state yet', detail: null });
  });

  it('speaks for the same stream as the tile: the better of the two while either plays', () => {
    const h = health('offline', 5 * S, { sub: 'stalled' });
    expect(full(h).headline).toBe('Stalled');
    expect(tileState({ health: h, now: NOW, timeZone: 'Europe/London' }).chip).toMatch(/^Stalled/);
  });

  it('keeps every word the tile says for a state, adding only what the tile has no room for', () => {
    for (const h of [health('auth_failed', M), health('connecting', 20 * S)]) {
      const tile = tileState({ health: h, now: NOW, timeZone: 'Europe/London' });
      expect(full(h).detail).toContain(tile.detail!);
    }
  });

  it('offline says what the tile says in this order: the last picture’s clock, then its age', () => {
    const h = health('offline', 11 * M, { last: 12 * M });
    const tile = tileState({ health: h, now: NOW, timeZone: 'Europe/London' });
    expect([tile.detail, tile.more]).toEqual(['No picture for 12m', ' · last 11:31']);
    expect(full(h)).toEqual({ headline: 'Offline · reconnecting', detail: 'No picture since 11:31 (12m).' });
  });
});

describe('the server says offline itself, with its reason', () => {
  function judged(main: StreamState, since: number, extra: { last?: number; reason?: string | null } = {}): Health {
    const h = health(main, since, extra);
    for (const stream of [h.streams.main, h.streams.sub]) (stream as { offline_reason?: string | null }).offline_reason = extra.reason ?? null;
    return h;
  }
  it.each([
    ['stalled 12 s stays stalled', judged('stalled', 12 * S, { last: 12 * S }), { headline: 'Stalled', detail: 'No new picture from the camera for 12s' }],
    ['offline, unreachable', judged('offline', 11 * M, { last: 12 * M + 20 * S, reason: 'unreachable' }),
      { headline: 'Offline · reconnecting', detail: 'No picture since 11:31 (12m 20s). The camera can’t be reached.' }],
    ['offline, refused', judged('offline', 11 * M, { last: 12 * M + 20 * S, reason: 'refused' }),
      { headline: 'Offline · reconnecting', detail: 'No picture since 11:31 (12m 20s). The camera refused the connection.' }],
    ['offline, timed out, never a picture', judged('offline', 5 * M, { reason: 'timed_out' }),
      { headline: 'Offline · reconnecting', detail: 'Offline since 11:38 (5m). The camera isn’t answering.' }],
    ['offline, dropped', judged('offline', 5 * M, { last: 5 * M, reason: 'dropped' }),
      { headline: 'Offline · reconnecting', detail: 'No picture since 11:38 (5m). The camera closed the connection.' }],
    ['offline, a reason not known here', judged('offline', 5 * M, { last: 5 * M, reason: 'owls' }),
      { headline: 'Offline · reconnecting', detail: 'No picture since 11:38 (5m).' }],
  ] as const)('%s', (_, h, expected) => {
    expect(full(h)).toEqual(expected);
  });
});
