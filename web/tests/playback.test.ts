import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { MediaReply, Playback } from '../src/lib/sw/api';
import { PlaybackState } from '../src/lib/sw/playback';

let player: PlaybackState;
let actions: Playback[];
let barrier: ReturnType<typeof vi.fn<(paused?: boolean) => void>>;
const shown = (ptsUs: number, sequence: number) => ({ ptsUs, sequence });
const positioned = (request: number, target_us: number, sequence: number, preroll_pictures = 0): Extract<MediaReply, { type: 'positioned' }> => ({
  type: 'positioned', request, target_us, sequence, preroll_pictures, lane: 1, precision: 'exact',
});
const ack = (request: number): MediaReply => ({ type: 'accepted', request });
const rejected = (request: number): MediaReply => ({ type: 'rejected', request, error: { code: 'range_end', message: 'End' } });

beforeEach(() => {
  actions = [];
  barrier = vi.fn();
  player = new PlaybackState({ start_us: 0, end_us: 40_000_000 }, 32, {
    send: (action) => actions.push(action), barrier, clockReset: vi.fn(), finish: vi.fn(),
  });
  player.open();
});

it('holds a credit-controlled play, then explicitly resumes from the displayed sequence', () => {
  player.play();
  player.reply(positioned(1, 0, 0));
  player.grant(0, 0, 1000, 20, 0);
  expect(actions[1]).toMatchObject({ op: 'credit', for_request: 1 });
  expect(player.picture()).toBe(false);
  player.reply(ack(2), 2);
  expect(player.picture()).toBe(true);
  expect(player.decoded(shown(0, 0))).toBe('hold');
  player.presented(shown(0, 0), false);
  player.shortPause();
  player.grant(0, 0, 1000, 20, 100);
  expect(actions).toHaveLength(2);
  player.play();
  expect(actions).toHaveLength(2);
  player.pause();
  expect(barrier).toHaveBeenCalledTimes(1);
  player.reply(ack(3));
  expect(barrier).toHaveBeenCalledTimes(2);
  // An accepted pause keeps the picture on screen.
  expect(barrier).toHaveBeenLastCalledWith(true);
  player.play();
  expect(actions[3]).toEqual({ op: 'play', at_us: 0, exact_start: true, rate_quarters: 4, sequence: 0 });
  player.reply(positioned(4, 0, 0));
  expect(player.decoded(shown(0, 0))).toBe('skip');
});

it('can hold and pause buffered pictures after the recorder ends delivery', () => {
  player.play();
  player.reply(positioned(1, 0, 1));
  player.presented(shown(0, 1), false);
  player.reply({ type: 'closed', lane: 1, reason: 'ended' });
  expect(player.draining).toBe(true);
  expect(player.shortPause()).toBe(true);
  expect(player.mayPresent).toBe(false);
  expect(player.play()).toBe(true);
  expect(player.mayPresent).toBe(true);
  player.presented(shown(50_000, 2), false);
  expect(player.pause()).toBe(true);
  player.drained();
  expect(player.status).toMatchObject({ phase: 'paused', displayed: shown(50_000, 2) });
  expect(player.terminal).toBe(true);
  expect(player.draining).toBe(false);
  expect(barrier).toHaveBeenCalledTimes(2);
  expect(actions).toHaveLength(1);
});

it('preserves accepted epoch and remaining credit after a rejected step', () => {
  player.play();
  player.reply(positioned(1, 10, 1));
  player.grant(0, 0, 10, 20);
  player.reply(ack(2));
  player.picture();
  player.decoded(shown(10, 1));
  player.presented(shown(10, 1), false);
  const credit = player.remainingCredit;
  player.step('backward');
  expect(player.mayPresent).toBe(false);
  player.reply(rejected(3));
  expect(barrier).toHaveBeenCalledTimes(1);
  expect(player.remainingCredit).toBe(credit);
  expect(player.status.phase).toBe('playing');
  expect(player.status.displayed).toEqual(shown(10, 1));
});

it('coalesces scrubs through target decode and sends one final seek on release', () => {
  player.scrub(50);
  player.scrub(60);
  player.reply(positioned(1, 40, 8, 1));
  player.scrub(70);
  player.seek(80);
  expect(actions).toEqual([{ op: 'scrub', at_us: 50 }]);
  expect(player.picture()).toBe(true);
  expect(player.decoded(shown(30, 7))).toBe('skip');
  player.grant(0, 0, 1000, 20);
  expect(actions[1]).toEqual({ op: 'credit', for_request: 1, pictures: 1 });
  player.reply(ack(2));
  expect(player.picture()).toBe(true);
  expect(player.needsPreviewDrain).toBe(true);
  expect(player.decoded(shown(40, 8))).toBe('once');
  expect(player.needsPreviewDrain).toBe(false);
  player.presented(shown(40, 8), true);
  expect(actions[2]).toEqual({ op: 'seek', at_us: 80 });
  expect(actions).toHaveLength(3);
});

it('grants one key for a bounded backward step and keeps a chronological gap notice', () => {
  player.status.displayed = shown(30_000_000, 600);
  player.step('backward');
  expect(actions[0]).toEqual({ op: 'step', direction: 'backward', from_us: 30_000_000, sequence: 600 });
  player.reply({ ...positioned(1, 0, 0), type: 'positioned', precision: 'decode_limit', lane: 1,
    request: 1, sequence: 0, target_us: 0, preroll_pictures: 0 });
  player.reply({ type: 'gap', request: 1, lane: 1, start_us: 10_000_000, end_us: 20_000_000 });
  player.grant(0, 0, 1000, 20);
  expect(actions[1]).toEqual({ op: 'credit', for_request: 1, pictures: 1 });
  expect(player.status.gap?.start_us).toBe(10_000_000);
  expect(player.status.target?.precision).toBe('decode_limit');
});

it('uses a fresh key-only play on a high-speed change', () => {
  player.status.displayed = shown(10, 2);
  player.play(64);
  expect(actions[0]).toEqual({ op: 'play', at_us: 11, rate_quarters: 64 });
});

it('keeps the active epoch and its credit after a temporary unavailable rejection', () => {
  player.play();
  player.reply(positioned(1, 10, 5));
  player.grant(0, 0, 1000, 20, 0);
  player.reply(ack(2), 10);
  const credit = player.remainingCredit;
  player.seek(20);
  player.reply({ type: 'rejected', request: 3, error: { code: 'unavailable', message: 'Temporary storage failure' } });
  expect(player.status.phase).toBe('playing');
  expect(player.status.error).toBe('Temporary storage failure');
  expect(player.remainingCredit).toBe(credit);
  expect(barrier).toHaveBeenCalledTimes(1);
  expect(player.picture()).toBe(true);
});

it('uses one credit and pauses when ordinary play falls back to a decode-limit key', () => {
  player.play();
  player.reply({ ...positioned(1, 20, 5), precision: 'decode_limit' });
  player.grant(0, 0, 1000, 20);
  expect(actions[1]).toEqual({ op: 'credit', for_request: 1, pictures: 1 });
  player.reply(ack(2));
  expect(player.picture()).toBe(true);
  expect(player.needsPreviewDrain).toBe(true);
  const picture = shown(20, 5);
  expect(player.decoded(picture)).toBe('once');
  player.presented(picture, true);
  expect(player.status.phase).toBe('paused');
  expect(player.isPlay).toBe(false);
  player.grant(0, 0, 1000, 20);
  expect(actions).toHaveLength(2);
});

it('keeps the latest preview during a pending seek and clears stale previews on explicit commands', () => {
  player.seek(10);
  player.scrub(20);
  player.seek(30);
  player.reply(positioned(1, 10, 1));
  const old = shown(10, 1);
  expect(player.decoded(old)).toBe('once');
  player.presented(old, true);
  expect(actions[1]).toEqual({ op: 'seek', at_us: 30 });
  player.scrub(40);
  player.pause();
  player.reply(positioned(2, 30, 3));
  player.grant(0, 0, 1000, 20);
  expect(actions[2]).toEqual({ op: 'pause' });
  player.reply(ack(3));
  player.grant(0, 0, 1000, 20);
  expect(actions).toHaveLength(3);
});

it('allows the advertised window at high RTT and reserves only one maximum record', () => {
  const sent: Playback[] = [];
  const state = new PlaybackState({ start_us: 0, end_us: 1_000_000 }, 128, {
    send: (action) => sent.push(action), barrier: vi.fn(), clockReset: vi.fn(), finish: vi.fn(),
  });
  state.open();
  state.rttMs = 2000;
  state.play(16);
  state.reply(positioned(1, 0, 1));
  state.grant(0, 40 * 1024 * 1024, 1024, 30);
  expect(sent[1]).toMatchObject({ op: 'credit', pictures: 128 });
});

it('preserves all correlated gaps and ignores gaps for other lanes', () => {
  player.seek(50);
  player.reply(positioned(1, 50, 10));
  const gap = { type: 'gap', lane: 1, request: 1, start_us: 0, end_us: 10 } as const;
  player.reply({ ...gap, lane: 2 });
  player.reply(gap);
  player.reply({ ...gap, start_us: 20, end_us: 30 });
  expect(player.status.gaps.map(({ start_us }) => start_us)).toEqual([0, 20]);
});

it('anchors a queued step on the picture the previous step actually showed', () => {
  player.status.displayed = shown(10, 1);
  player.step('forward');
  player.step('forward');
  player.reply(positioned(1, 20, 2));
  player.grant(0, 0, 1000, 20);
  expect(actions[1]).toMatchObject({ op: 'credit', for_request: 1 });
  player.reply(ack(2));
  player.picture();
  expect(player.decoded(shown(20, 2))).toBe('once');
  expect(actions).toHaveLength(2);
  player.presented(shown(20, 2), true);
  expect(actions[2]).toEqual({ op: 'step', direction: 'forward', from_us: 20, sequence: 2 });
  player.reply(positioned(3, 30, 3));
  expect(player.decoded(shown(30, 3))).toBe('once');
  player.presented(shown(30, 3), true);
  expect(player.status.displayed).toEqual(shown(30, 3));
});

it.each(['pause', 'shortPause'] as const)('waits for the first play picture before queued %s', (pause) => {
  player.play();
  player[pause]();
  player.reply(positioned(1, 0, 1));
  player.grant(0, 0, 1000, 20);
  expect(actions[1]).toMatchObject({ op: 'credit' });
  player.reply(ack(2));
  player.picture();
  expect(player.decoded(shown(0, 1))).toBe('hold');
  expect(player.mayPresent).toBe(true);
  player.presented(shown(0, 1), false);
  if (pause === 'pause') {
    expect(actions[2]).toEqual({ op: 'pause' });
    player.reply(ack(3));
  } else {
    expect(actions).toHaveLength(2);
  }
  expect(player.status.phase).toBe(pause === 'pause' ? 'paused' : 'held');
  expect(player.status.displayed).toEqual(shown(0, 1));
});

it('says whether the picture on screen was the newest recorded picture of a following binding', () => {
  expect(player.status.liveEdge).toBe(false);
  player.presented({ ...shown(10, 1), liveEdge: true }, false);
  expect(player.status).toMatchObject({ displayed: { ptsUs: 10, sequence: 1 }, liveEdge: true });
  player.presented(shown(20, 2), false);
  expect(player.status.liveEdge).toBe(false);
});

it('says which asked-for time the current position answers', () => {
  expect(player.status.asked).toBeNull();
  player.seek(1_000);
  player.seek(2_000);
  player.reply(positioned(1, 900, 3));
  expect(player.status).toMatchObject({ asked: 1_000, target: { request: 1 } });
  player.presented(shown(900, 3), true);
  const second = actions.findIndex((action) => action.op === 'seek' && action.at_us === 2_000) + 1;
  expect(second).toBe(2);
  player.reply(positioned(second, 1_950, 4));
  expect(player.status.asked).toBe(2_000);
  player.presented(shown(1_950, 4), true);
  player.step('forward');
  const step = actions.findIndex((action) => action.op === 'step') + 1;
  player.reply(positioned(step, 2_000, 5));
  expect(player.status.asked).toBeNull();
  player.seek(3_000);
  player.open({ start_us: 0, end_us: 10 });
  expect(player.status.asked).toBeNull();
  expect(player.status.positioned).toBe(3);
  // After reopening a channel, request numbers start again but the lane-lifetime positioned count keeps growing.
  player.seek(4_000);
  const afterReopen = actions.length;
  player.reply(positioned(afterReopen, 3_950, 6));
  expect(player.status.positioned).toBe(4);
});

it('keeps its credit the pictures read ahead for boxes, within the server’s window', () => {
  player.play();
  player.reply(positioned(1, 0, 0));
  // 20 pictures a second with a 10 ms round trip: 17 pictures ahead.
  player.grant(0, 0, 1000, 20, 0);
  expect(actions[1]).toMatchObject({ op: 'credit', pictures: 17 });
  player.reply(ack(2), 2);
  // 21 pictures read ahead for boxes (a sample every second at 20 pictures a second).
  player.grant(0, 0, 1000, 20, 0, 32, 21);
  expect(actions[2]).toMatchObject({ op: 'credit', pictures: 4 });
  player.reply(ack(3), 3);
  // Never past the server's window.
  player.grant(0, 0, 1000, 20, 0, 32, 81);
  expect(actions[3]).toMatchObject({ op: 'credit', pictures: 11 });
});

// A clip on a server a long way off took five seconds to start (2026-12-27): its lead-in came in small batches, each a
// round trip, and was sent twice, for the seek and again for the play behind it.
it('asks for a whole lead-in at once, however short the round trip was thought to be', () => {
  const sent: Playback[] = [];
  const state = new PlaybackState({ start_us: 0, end_us: 1_000_000 }, 64, {
    send: (action) => sent.push(action), barrier: vi.fn(), clockReset: vi.fn(), finish: vi.fn(),
  });
  state.open();
  state.seek(50);
  state.reply(positioned(1, 50, 48, 48));
  state.grant(0, 0, 1000, 20, 0);
  expect(sent[1]).toEqual({ op: 'credit', for_request: 1, pictures: 49 });
});

describe('a seek that play follows', () => {
  const primed = () => {
    player.seek(50, 4);
    expect(actions).toEqual([{ op: 'play', at_us: 50, rate_quarters: 4 }, { op: 'credit', for_request: 1, pictures: 32 }]);
  };

  it('is one play, its first credit sent with it, held on its first picture until told to play', () => {
    primed();
    player.reply(positioned(1, 50, 7, 1));
    expect(player.status).toMatchObject({ phase: 'positioning', asked: 50 });
    player.reply(ack(2));
    expect(player.remainingCredit).toBe(32);
    player.picture();
    expect(player.decoded(shown(20, 6))).toBe('skip');
    player.picture();
    expect(player.decoded(shown(50, 7))).toBe('hold');
    player.presented(shown(50, 7), false);
    expect(player.status).toMatchObject({ phase: 'paused', displayed: shown(50, 7) });
    expect(player.mayPresent).toBe(false);
    player.play(4);
    expect(player.mayPresent).toBe(true);
    expect(player.status.phase).toBe('playing');
    // Nothing is asked for again.
    expect(actions.filter((action) => action.op !== 'credit')).toHaveLength(1);
  });

  it('is an ordinary seek after all in a gap, and where the server has nothing to play', () => {
    primed();
    // Also from the last picture's own time, just before the gap the server names.
    player.reply(positioned(1, 900_000, 7));
    player.reply({ type: 'gap', lane: 1, request: 1, start_us: 60, end_us: 900_000 });
    expect(actions[2]).toEqual({ op: 'seek', at_us: 50 });
    expect(player.mayPresent).toBe(false);
    player.reply(ack(2));
    player.reply(positioned(3, 39, 6));
    player.presented(shown(39, 6), true);
    expect(player.status).toMatchObject({ phase: 'paused', asked: 50, error: '', gaps: [] });
    player.seek(60, 4);
    player.reply(rejected(4));
    expect(actions.at(-1)).toEqual({ op: 'seek', at_us: 60 });
    expect(player.status.error).toBe('');
  });

  it('gives way at once to a pause, and is not taken for a lane that plays, while its picture is on its way', () => {
    primed();
    player.reply(positioned(1, 50, 7, 5));
    expect(player.isPlay).toBe(false);
    player.pause();
    expect(actions.at(-1)).toEqual({ op: 'pause' });
  });

  it('can be played at another speed from its first picture', () => {
    primed();
    player.reply(positioned(1, 50, 7));
    player.presented(shown(50, 7), false);
    player.play(8);
    expect(actions.at(-1)).toMatchObject({ op: 'play', rate_quarters: 8, exact_start: true, sequence: 7 });
  });
});
