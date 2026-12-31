import { describe, expect, it } from 'vitest';
import type { Health, StreamState } from '../src/lib/sw/api';
import { formatClock, formatDuration, nextDurationChange, nextMidnight, streamFor, tileState, type TileState } from '../src/ui/tile-state';

// 2026-12-13 11:43:20 in Europe/London (UTC in December).
const NOW = Date.UTC(2026, 11, 13, 11, 43, 20);
const ago = (ms: number) => (NOW - ms) * 1000;
const S = 1000, M = 60 * S, H = 60 * M;

function health(main: StreamState, mainSince: number, extra: { last?: number; sub?: StreamState } = {}): Health {
  const stream = (state: StreamState) => ({
    state, since_us: ago(mainSince), reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' },
    ...(extra.last === undefined ? {} : { last_picture_us: ago(extra.last) }),
  });
  return { capabilities: [], streams: { main: stream(main), sub: stream(extra.sub ?? main) } } as unknown as Health;
}

const state = (h: Health | undefined): TileState => tileState({ health: h, now: NOW, timeZone: 'Europe/London' });
const words = (s: TileState) => [s.tone, s.pulse, s.chip, s.detail, s.more];

describe('the words and dot for every health state', () => {
  it.each([
    ['live', health('live', 30 * M), ['live', false, null, null, null], 'Live'],
    ['connecting, just now', health('connecting', 3 * S), ['slow', true, 'Connecting', null, null], 'Connecting'],
    ['connecting, 9.9 s', health('connecting', 9_900), ['slow', true, 'Connecting', null, null], 'Connecting'],
    ['connecting, 10 s', health('connecting', 10 * S), ['slow', true, 'Connecting', 'Still connecting…', null], 'Still connecting'],
    ['connecting, an hour', health('connecting', H), ['slow', true, 'Connecting', 'Still connecting…', null], 'Still connecting'],
    ['stalled 8 s', health('stalled', 8 * S), ['slow', false, 'Stalled 8s', null, null], 'Stalled for 8s'],
    ['stalled 9.9 s', health('stalled', 9_900), ['slow', false, 'Stalled 9s', null, null], 'Stalled for 9s'],
    ['offline 12 m, last picture 11:31', health('offline', 11 * M, { last: 12 * M + 20 * S }),
      ['bad', false, 'Offline', 'No picture for 12m 20s', ' · last 11:31'], 'Offline. No picture for 12m 20s, last 11:31'],
    ['offline with no picture ever', health('offline', 5 * M),
      ['bad', false, 'Offline', 'Offline for 5m', ' · since 11:38'], 'Offline. Offline for 5m, since 11:38'],
    ['offline since yesterday', health('offline', 26 * H, { last: 26 * H }),
      ['bad', false, 'Offline', 'No picture for 1d 2h', ' · last 12 Dec 09:43'], 'Offline. No picture for 1d 2h, last 12 Dec 09:43'],
    ['password rejected', health('auth_failed', 3 * M), ['bad', false, 'Offline', 'Camera password rejected', null], 'Offline. Camera password rejected'],
    ['refused', health('refused', 3 * M), ['bad', false, 'Offline', 'Camera refused the connection', null], 'Offline. Camera refused the connection'],
    ['unsupported', health('unsupported', 3 * M), ['bad', false, 'Offline', 'Camera stream not supported', null], 'Offline. Camera stream not supported'],
    // A Disabled camera has no tile: its stream's `disabled` has no words of its own.
    ['disabled', health('disabled', 3 * M), ['off', false, null, null, null], 'No state yet'],
  ] as const)('%s', (_, h, expected, spoken) => {
    const s = state(h);
    expect(words(s)).toEqual(expected);
    expect(s.spoken).toBe(spoken);
  });

  it('says nothing for a camera with no health yet', () => {
    expect(words(state(undefined))).toEqual(['off', false, null, null, null]);
  });

  it('says nothing for a state this client does not know', () => {
    expect(words(state(health('sleeping' as StreamState, M)))).toEqual(['off', false, null, null, null]);
  });

  it('never counts a negative duration when the browser clock is behind the recorder', () => {
    expect(state(health('stalled', -5 * S)).chip).toBe('Stalled 0s');
  });
});

describe('whether a picture may still come (the first-load sheen)', () => {
  it.each([
    ['no state yet', undefined, true, true],
    ['live', health('live', M), true, true],
    ['connecting', health('connecting', S), true, true],
    ['stalled', health('stalled', S), true, true],
    ['offline', health('offline', M, { last: M }), true, true],
    ['an unknown state', health('sleeping' as StreamState, M), true, true],
    ['password rejected', health('auth_failed', M), true, false],
    ['refused', health('refused', M), true, false],
    ['unsupported', health('unsupported', M), true, false],
  ] as const)('%s: %s', (_, h, _enabled, expected) => {
    expect(state(h).awaitsPicture).toBe(expected);
  });
});

describe('which stream a tile speaks for', () => {
  const STATES = ['live', 'stalled', 'connecting', 'offline', 'refused', 'auth_failed', 'unsupported', 'disabled'] as const;
  // Every pairing: the row is main's state, each column sub's state in the order of STATES; m speaks for main, s for sub.
  //                              live  stall conn  offl  refu  auth  unsu  disa
  const PICKS: Record<(typeof STATES)[number], string> = {
    live:                       'm     m     m     m     m     m     m     m',
    stalled:                    's     m     m     m     m     m     m     m',
    connecting:                 's     s     m     m     m     m     m     m',
    offline:                    's     s     s     m     s     s     s     m',
    refused:                    's     s     s     m     m     m     m     m',
    auth_failed:                's     s     s     m     s     m     m     m',
    unsupported:                's     s     s     m     s     s     m     m',
    disabled:                   's     s     s     s     s     s     s     m',
  };
  const pairs = STATES.flatMap((main) => PICKS[main].split(/\s+/).map((pick, column) => [main, STATES[column], pick] as const));

  it('the table has all 64 pairings', () => {
    expect(pairs).toHaveLength(64);
  });

  it.each(pairs)('main %s and sub %s: %s', (main, sub, pick) => {
    const h = health(main, M, { sub });
    expect(streamFor(h)).toBe(pick === 'm' ? h.streams.main : h.streams.sub);
  });

  it.each([
    ['sub has the more recent picture', 20 * M, 5 * M, 'sub'],
    ['main has the more recent picture', 5 * M, 20 * M, 'main'],
    ['the same picture time', 5 * M, 5 * M, 'main'],
    ['only sub ever had a picture', undefined, 5 * M, 'sub'],
    ['only main ever had a picture', 5 * M, undefined, 'main'],
    ['neither ever had a picture', undefined, undefined, 'main'],
  ] as const)('both offline, %s: %s', (_, mainLast, subLast, expected) => {
    const stream = (last: number | undefined) => ({
      state: 'offline', since_us: ago(M), reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' },
      ...(last === undefined ? {} : { last_picture_us: ago(last) }),
    });
    const h = { capabilities: [], streams: { main: stream(mainLast), sub: stream(subLast) } } as unknown as Health;
    expect(streamFor(h)).toBe(expected === 'main' ? h.streams.main : h.streams.sub);
  });

  it('a rejected password on one stream is said rather than plain offline on the other', () => {
    expect(state(health('offline', M, { sub: 'auth_failed' })).detail).toBe('Camera password rejected');
  });
});

describe('when the words change on their own', () => {
  it.each([
    ['live never', health('live', M), null],
    ['connecting: at ten seconds', health('connecting', 3 * S), NOW + 7 * S],
    ['still connecting never', health('connecting', 20 * S), null],
    ['stalled: the next second', health('stalled', 8_400), NOW + 600],
    ['offline under an hour: the next second', health('offline', M, { last: 5 * M + 250 }), NOW + 750],
    ['offline for hours: the next minute', health('offline', 3 * H, { last: 3 * H + 10 * S }), NOW + 50 * S],
    ['offline for days: the next hour', health('offline', 30 * H, { last: 30 * H + 10 * M }), NOW + 50 * M],
    ['password rejected never', health('auth_failed', M), null],
    ['disabled never', health('disabled', M), null],
  ] as const)('%s', (_, h, expected) => {
    expect(state(h).changesAt).toBe(expected);
  });

  it('changes at most once a second', () => {
    for (const elapsed of [0, 1, 999, 1000, 59_999, 3_599_999]) {
      expect(nextDurationChange(NOW - elapsed, NOW) - NOW).toBeGreaterThan(0);
      expect(nextDurationChange(NOW - elapsed, NOW) - NOW).toBeLessThanOrEqual(1000);
    }
  });
});

describe('durations and times', () => {
  it.each([
    [0, '0s'], [999, '0s'], [8 * S, '8s'], [59 * S, '59s'], [M, '1m'], [12 * M + 5 * S, '12m 5s'],
    [H, '1h'], [3 * H + 5 * M + 59 * S, '3h 5m'], [24 * H, '1d'], [50 * H, '2d 2h'], [-5 * S, '0s'],
  ])('%i ms is %s', (ms, expected) => {
    expect(formatDuration(ms)).toBe(expected);
  });

  it.each([
    ['today in London', NOW - 12 * M, 'Europe/London', '11:31'],
    ['today in New York, five hours behind', NOW - 12 * M, 'America/New_York', '06:31'],
    ['yesterday', NOW - 26 * H, 'Europe/London', '12 Dec 09:43'],
    ['a zone the browser does not know is UTC', NOW - 12 * M, 'Not/AZone', '11:31'],
  ])('%s', (_, ms, zone, expected) => {
    expect(formatClock(ms, NOW, zone)).toBe(expected);
  });

  it('never falls back to the browser’s own zone', () => {
    const was = process.env.TZ;
    try {
      process.env.TZ = 'America/Los_Angeles';
      // Zones no other test here asks for, as the formatters are kept by zone.
      for (const zone of ['', 'Nowhere/AtAll']) expect(formatClock(NOW - 12 * M, NOW, zone)).toBe('11:31');
    } finally {
      if (was === undefined) delete process.env.TZ; else process.env.TZ = was;
    }
  });
});

describe('across midnight and across years', () => {
  it.each([
    ['the same day a year before', Date.UTC(2025, 11, 13, 11, 31), Date.UTC(2026, 11, 13, 11, 43), 'Europe/London', '13 Dec 2025 11:31'],
    ['New Year’s Eve, seen just after midnight', Date.UTC(2026, 11, 31, 23, 50), Date.UTC(2027, 0, 1, 0, 5), 'Europe/London', '31 Dec 2026 23:50'],
    ['today by the recorder’s zone though yesterday in UTC', Date.UTC(2026, 11, 14, 4, 30), Date.UTC(2026, 11, 14, 4, 59), 'America/New_York', '23:30'],
    ['yesterday by the recorder’s zone though today in UTC', Date.UTC(2026, 11, 14, 4, 30), Date.UTC(2026, 11, 14, 5, 1), 'America/New_York', '13 Dec 23:30'],
    ['this year, another day', Date.UTC(2026, 0, 2, 9, 0), Date.UTC(2026, 11, 13, 11, 43), 'Europe/London', '2 Jan 09:00'],
  ])('%s', (_, ms, now, zone, expected) => {
    expect(formatClock(ms, now, zone)).toBe(expected);
  });

  it.each([
    // [what, now, zone, next midnight]
    ['New York in winter, five hours behind', Date.UTC(2026, 11, 14, 4, 59, 30), 'America/New_York', Date.UTC(2026, 11, 14, 5, 0)],
    ['Tokyo, nine hours ahead', Date.UTC(2026, 11, 13, 11, 43), 'Asia/Tokyo', Date.UTC(2026, 11, 13, 15, 0)],
    ['London in summer time, an hour ahead', Date.UTC(2026, 9, 24, 22, 30), 'Europe/London', Date.UTC(2026, 9, 24, 23, 0)],
    ['London before the clocks go back that night: midnight in winter time', Date.UTC(2026, 9, 25, 0, 30), 'Europe/London', Date.UTC(2026, 9, 26, 0, 0)],
    ['London before the clocks go forward: midnight in summer time', Date.UTC(2026, 2, 28, 12, 0), 'Europe/London', Date.UTC(2026, 2, 29, 0, 0)],
    ['London the day the clocks went forward', Date.UTC(2026, 2, 29, 12, 0), 'Europe/London', Date.UTC(2026, 2, 29, 23, 0)],
    ['exactly at midnight: the next one', Date.UTC(2026, 11, 14, 0, 0), 'Europe/London', Date.UTC(2026, 11, 15, 0, 0)],
  ])('next midnight: %s', (_, now, zone, expected) => {
    expect(nextMidnight(now, zone)).toBe(expected);
  });

  it('an offline camera last seen at 22:00 today gains its date at midnight in New York, not 30 s later', () => {
    const zone = 'America/New_York';
    // Offline since 22:00:30 on 13 December in New York (03:00:30 UTC on the 14th), seen at 23:59:30.
    const last = Date.UTC(2026, 11, 14, 3, 0, 30);
    const now = Date.UTC(2026, 11, 14, 4, 59, 30);
    const offline = (at: number) => tileState({
      now: at, timeZone: zone,
      health: ({
        capabilities: [], streams: {
          main: { state: 'offline', since_us: last * 1000, last_picture_us: last * 1000, reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' } },
          sub: { state: 'disabled', since_us: last * 1000, reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' } },
        },
      } as unknown as Health),
    });
    const before = offline(now);
    expect([before.detail, before.more]).toEqual(['No picture for 1h 59m', ' · last 22:00']);
    expect(before.changesAt).toBe(Date.UTC(2026, 11, 14, 5, 0, 0));
    const after = offline(before.changesAt!);
    expect([after.detail, after.more]).toEqual(['No picture for 1h 59m', ' · last 13 Dec 22:00']);
  });
});

describe('health times are the server’s, read with its clock', () => {
  it('a device clock 5 minutes behind the server says the same as one that agrees with it', () => {
    const skew = 5 * M;
    // Health stamped by the server, whose clock reads NOW + skew while this device reads NOW.
    const serverAgo = (ms: number) => (NOW + skew - ms) * 1000;
    const stream = (state: StreamState, since: number, last?: number) => ({
      state, since_us: serverAgo(since), reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' },
      ...(last === undefined ? {} : { last_picture_us: serverAgo(last) }),
    });
    const skewed = (state: StreamState, since: number, last?: number) =>
      ({ capabilities: [], streams: { main: stream(state, since, last), sub: stream(state, since, last) } }) as unknown as Health;
    const read = (h: Health) => tileState({ health: h, now: NOW, timeZone: 'Europe/London', offsetMs: skew });
    const offline = read(skewed('offline', 11 * M, 12 * M + 20 * S));
    expect([offline.detail, offline.more]).toEqual(['No picture for 12m 20s', ' · last 11:36']);
    expect(offline.changesAt).toBe(NOW + 1_000);
    expect(read(skewed('stalled', 8 * S)).chip).toBe('Stalled 8s');
    expect(read(skewed('connecting', 3 * S)).changesAt).toBe(NOW + 7 * S);
    // Without the offset the same health reads 5 minutes too young: an 8 s stall is not even begun.
    expect(tileState({ health: skewed('stalled', 8 * S), now: NOW, timeZone: 'Europe/London' }).chip).toBe('Stalled 0s');
  });
});

describe('the picture an offline tile is about', () => {
  it('the age shown is of the picture this view drew, when it drew one', () => {
    const h = health('offline', 2 * M, { last: 2 * M });
    const drawn = tileState({ health: h, now: NOW, timeZone: 'Europe/London', drawnAt: NOW - 5 * M });
    expect(words(drawn)).toEqual(['bad', false, 'Offline', 'No picture for 5m', ' · last 11:38']);
    expect(drawn.changesAt).toBe(nextDurationChange(NOW - 5 * M, NOW));
    // No picture drawn here: the server's last picture.
    expect(tileState({ health: h, now: NOW, timeZone: 'Europe/London', drawnAt: null }).detail).toBe('No picture for 2m');
    // The view's picture never decides offline: health with a fresh picture stays Stalled whatever the view drew.
    expect(tileState({ health: health('stalled', 12 * S, { last: S }), now: NOW, timeZone: 'Europe/London', drawnAt: NOW - M }).tone).toBe('slow');
  });
});

// The server says offline itself, with `offline_reason`: the tile gives offline its treatment at once, with the
// reason in words, and a stall however long is a stall.
describe('the server says offline itself', () => {
  function judged(main: StreamState, since: number, extra: { last?: number; reason?: string | null } = {}): Health {
    const h = health(main, since, extra);
    for (const stream of [h.streams.main, h.streams.sub]) (stream as { offline_reason?: string | null }).offline_reason = extra.reason ?? null;
    return h;
  }

  it.each([
    ['stalled 12 s after its last picture stays stalled', judged('stalled', 12 * S, { last: 12 * S }), ['slow', false, 'Stalled 12s', null, null], 'Stalled for 12s'],
    ['stalled 25 s, never a picture, stays stalled', judged('stalled', 25 * S), ['slow', false, 'Stalled 25s', null, null], 'Stalled for 25s'],
    ['offline, unreachable', judged('offline', 2 * M, { last: 2 * M + 10 * S, reason: 'unreachable' }),
      ['bad', false, 'Offline', 'No picture for 2m 10s', ' · last 11:41 · Can’t reach the camera'], 'Offline. No picture for 2m 10s, last 11:41. Can’t reach the camera'],
    ['offline, refused', judged('offline', 2 * M, { last: 2 * M + 10 * S, reason: 'refused' }),
      ['bad', false, 'Offline', 'No picture for 2m 10s', ' · last 11:41 · Connection refused'], 'Offline. No picture for 2m 10s, last 11:41. Connection refused'],
    ['offline, timed out, never a picture', judged('offline', 5 * M, { reason: 'timed_out' }),
      ['bad', false, 'Offline', 'Offline for 5m', ' · since 11:38 · Not answering'], 'Offline. Offline for 5m, since 11:38. Not answering'],
    ['offline, dropped', judged('offline', 30 * S, { last: 40 * S, reason: 'dropped' }),
      ['bad', false, 'Offline', 'No picture for 40s', ' · last 11:42 · Connection dropped'], 'Offline. No picture for 40s, last 11:42. Connection dropped'],
    ['offline for a reason this client does not know', judged('offline', 30 * S, { last: 40 * S, reason: 'eaten_by_owls' }),
      ['bad', false, 'Offline', 'No picture for 40s', ' · last 11:42'], 'Offline. No picture for 40s, last 11:42'],
  ] as const)('%s', (_, h, expected, spoken) => {
    const s = state(h);
    expect(words(s)).toEqual(expected);
    expect(s.spoken).toBe(spoken);
  });

  it('a stall changes its words each second and never turns offline by itself', () => {
    // Its picture 9.5 s ago, the stall 9.2 s old: the next second of the stall, not 10 s after the picture.
    const s = state(judged('stalled', 9_200, { last: 9_500 }));
    expect(s.changesAt).toBe(NOW + 800);
  });
});
