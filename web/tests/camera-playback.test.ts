import { describe, expect, it } from 'vitest';
import type { Direction } from '../src/lib/sw/api';
import type { PlaybackStatus } from '../src/lib/sw/playback';
import {
  CameraPlayback, NORMAL_RATE, laneRange, playbackMessage, ENDED_NEAR_NOW_US, FOLLOW_NEAR_US, GAP_EDGE_US, GAP_NOTICE_MS, LIVE_SWITCH_WAIT_MS, LIVE_HOLD_MS, LOADING_AFTER_MS, RECORDER_LAG_US, RECORDER_WAIT_MS, type PlaybackOptions, type PlaybackView, type RecordedLane,
} from '../src/ui/camera-playback';
import { MEDIA_LOST } from '../src/lib/sw/retry';
import { stillStopOf } from '../src/ui/stills';
import { FakeClock } from './camera-fakes';

const S = 1_000_000;
const NOW = 1_800_000_000 * S;

const positioned = (request: number, target_us: number, sequence = 1) => ({
  type: 'positioned' as const, lane: 1, request, target_us, sequence, preroll_pictures: 0, precision: 'exact' as const,
});

/** A recorded lane that records what it is told and reports the statuses a test gives it. */
class FakeLane implements RecordedLane {
  calls: string[] = [];
  private requests = 0;
  constructor(readonly range = { start_us: NOW - 30 * 86_400 * S, end_us: NOW + 3 * 86_400 * S }, readonly profile?: string) {}
  status: PlaybackStatus = {
    phase: 'paused', displayed: null, target: null, gap: null, gaps: [], error: '', rateQuarters: 4, achieved: 0,
    decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null, positioned: 0, afterPause: null,
  };
  private listener?: (status: PlaybackStatus) => void;
  onStatus(listener: (status: PlaybackStatus) => void) {
    this.listener = listener;
    return () => { this.listener = undefined; };
  }
  get listening() { return this.listener !== undefined; }
  play(rate?: number) { this.calls.push(rate === undefined || rate === 4 ? 'play' : `play ${rate}`); }
  pause() { this.calls.push('pause'); }
  shortPause() { this.calls.push('hold'); }
  step(direction: Direction) { this.calls.push(`step ${direction}`); }
  /** The speed play was said to follow each seek at, or undefined for a picture alone. */
  follows: (number | undefined)[] = [];
  seek(at: number, rate?: number) { this.calls.push(`seek ${at}`); this.follows.push(rate); }
  report(change: Partial<PlaybackStatus>) {
    this.status = { ...this.status, ...change };
    this.listener?.(this.status);
  }
  /** The lane shows the picture a seek at `asked` found, paused, with a fresh positioned request. */
  sought(asked: number, ptsUs = asked, change: Partial<PlaybackStatus> = {}) {
    const request = ++this.requests;
    const sequence = change.displayed?.sequence ?? 1;
    this.report({
      phase: 'paused',
      asked,
      displayed: { ptsUs, sequence },
      target: positioned(request, ptsUs, sequence),
      positioned: this.status.positioned + 1,
      error: '',
      ...change,
    });
  }
}

function fixture(opensRecorded = false, more: Partial<PlaybackOptions> = {}) {
  const clock = new FakeClock();
  const views: PlaybackView[] = [];
  const live = { inUse: [] as boolean[], drawn: 10, lastPtsUs: NOW - 60 * S as number | null };
  let turnedLive = 0;
  let now = NOW;
  const seeks: number[] = [];
  const playback = new CameraPlayback({
    seekSent: (at) => seeks.push(at),
    clock,
    opensRecorded,
    serverNowUs: () => now,
    changed: (view) => views.push(view),
    turnedLive: () => { turnedLive++; },
    live: { setInUse: (inUse) => live.inUse.push(inUse), stats: () => ({ drawn: live.drawn, lastPtsUs: live.lastPtsUs }) },
    ...more,
  });
  /** The screen's part: a new lane number makes a canvas and a lane, which it attaches. */
  const lanes: FakeLane[] = [];
  const attachNew = () => {
    const lane = new FakeLane();
    lanes.push(lane);
    playback.attach(lane);
    return lane;
  };
  /** Released at `at` from live: the lane is made and the seek answered. */
  const recordedAt = (at: number, pts = at) => {
    playback.release(at, null);
    const lane = attachNew();
    lane.sought(at, pts);
    return lane;
  };
  return {
    playback, clock, views, live, lanes, attachNew, recordedAt, seeks,
    get turnedLive() { return turnedLive; },
    setNow: (value: number) => { now = value; },
    get view() { return playback.view; },
  };
}

describe('release and seek', () => {
  it('asks for a lane, seeks on it once made, keeps the live picture until the recorded one is on screen, then pauses live', () => {
    const f = fixture();
    f.playback.release(NOW - 3_600 * S, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', lane: 1, seekUs: NOW - 3_600 * S, playheadUs: NOW - 3_600 * S, recordedShown: false, slow: false });
    expect(f.live.inUse).toEqual([]);
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${NOW - 3_600 * S}`]);
    // An older answer, or one still positioning, is not this seek's.
    lane.sought(NOW - 7_200 * S);
    lane.report({ phase: 'positioning', asked: NOW - 3_600 * S });
    expect(f.view.kind).toBe('seeking');
    lane.sought(NOW - 3_600 * S, NOW - 3_600 * S - 400_000);
    expect(f.view).toMatchObject({ kind: 'paused', recordedShown: true, pictureUs: NOW - 3_600 * S - 400_000,
      playheadUs: NOW - 3_600 * S - 400_000, seekUs: null });
    expect(f.live.inUse).toEqual([false]);
    expect(f.playback.usesLive).toBe(false);
  });

  it('reports each seek it sends to a lane, and none it replaced before a lane was there to take it', () => {
    const f = fixture();
    f.playback.release(NOW - 3_600 * S, null);
    f.playback.release(NOW - 1_800 * S, null);
    expect(f.seeks).toEqual([]);
    const lane = f.attachNew();
    expect(f.seeks).toEqual([NOW - 1_800 * S]);
    lane.sought(NOW - 1_800 * S);
    f.playback.release(NOW - 900 * S, null);
    expect(f.seeks).toEqual([NOW - 1_800 * S, NOW - 900 * S]);
    expect(f.seeks).toHaveLength(lane.calls.filter((call) => call.startsWith('seek ')).length);
  });

  it('says what it is loading after 250 ms, and not before', () => {
    const f = fixture();
    f.playback.release(NOW - 60 * S, null);
    f.clock.advance(LOADING_AFTER_MS - 1);
    expect(f.view.slow).toBe(false);
    f.clock.advance(1);
    expect(f.view).toMatchObject({ kind: 'seeking', slow: true });
    expect(f.playback.timers).toBe(0);
  });

  it('seeks again on the same lane, and a second release before the answer replaces the first', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.release(NOW - 500 * S, null);
    f.playback.release(NOW - 400 * S, null);
    expect(f.lanes).toHaveLength(1);
    expect(lane.calls).toEqual([`seek ${NOW - 600 * S}`, `seek ${NOW - 500 * S}`, `seek ${NOW - 400 * S}`]);
    lane.sought(NOW - 500 * S);
    expect(f.view.kind).toBe('seeking');
    lane.sought(NOW - 400 * S);
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 400 * S });
  });

  it('cancels a pending seek when a new drag starts: the lane is paused behind it and the picture stays', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.release(NOW - 300 * S, null);
    f.playback.dragStart();
    expect(lane.calls.at(-1)).toBe('pause');
    expect(f.view).toMatchObject({ kind: 'paused', seekUs: null, slow: false, pictureUs: NOW - 600 * S, playheadUs: NOW - 600 * S, lane: 1 });
    f.clock.advance(LOADING_AFTER_MS);
    expect(f.view.slow).toBe(false);
    // The pause behind it means its picture is never drawn; were one drawn all the same, the playhead would show it,
    // as it shows whatever picture is on screen, but the state stays paused.
    lane.sought(NOW - 300 * S);
    expect(f.view).toMatchObject({ kind: 'paused', playheadUs: NOW - 300 * S });
  });

  it('keeps a lane asked for from live when a drag cancels the seek before any recorded picture, and seeks on it next', () => {
    const f = fixture();
    f.playback.release(NOW - 300 * S, null);
    f.playback.dragStart();
    expect(f.view).toMatchObject({ kind: 'paused', lane: 1, recordedShown: false });
    // The lane made late has only the next release queued.
    f.playback.release(NOW - 200 * S, null);
    expect(f.view.lane).toBe(1);
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${NOW - 200 * S}`]);
    expect(f.live.inUse).toEqual([]);
  });

  it('shows the gap state when a seek lands in a gap, with the next footage, and plays on from there', () => {
    const f = fixture();
    f.playback.release(NOW - 900 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: NOW - 800 * S };
    lane.sought(NOW - 900 * S, NOW - 800 * S, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'gap', playheadUs: NOW - 900 * S, pictureUs: NOW - 800 * S,
      gap: { atUs: NOW - 900 * S, nextUs: NOW - 800 * S, playing: false } });
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play');
    expect(f.view).toMatchObject({ kind: 'playing', gap: null });
  });

  it('stands at a moment nothing is recorded at when asked to play from it, and plays where there is video (movement in an area)', () => {
    const f = fixture();
    f.playback.playAt(NOW - 900 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: NOW - 800 * S };
    lane.sought(NOW - 900 * S, NOW - 800 * S, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'gap', playheadUs: NOW - 900 * S, gap: { playing: false } });
    expect(lane.calls).not.toContain('play');
    f.playback.playAt(NOW - 700 * S, null);
    lane.sought(NOW - 700 * S);
    expect(f.view.kind).toBe('playing');
  });

  it('moves the playhead inside a paused gap without asking the lane (onto a still), and plays on from the next footage', () => {
    const f = fixture();
    f.playback.release(NOW - 900 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: NOW - 800 * S };
    lane.sought(NOW - 900 * S, NOW - 800 * S, { gap, gaps: [gap] });
    expect(f.view.gap).toMatchObject({ startUs: NOW - 1_000 * S, endUs: NOW - 800 * S });
    const id = f.view.gap!.id;
    const calls = lane.calls.length;
    f.playback.moveInGap(NOW - 895 * S);
    expect(f.view).toMatchObject({ kind: 'gap', playheadUs: NOW - 895 * S, pictureUs: NOW - 800 * S,
      gap: { atUs: NOW - 895 * S, nextUs: NOW - 800 * S, playing: false, startUs: NOW - 1_000 * S, endUs: NOW - 800 * S, id } });
    expect(lane.calls.length).toBe(calls);
    // Only inside the lane's exact gap: not before its start, not to its end (the next footage) or past it.
    f.playback.moveInGap(NOW - 1_000 * S - 1);
    f.playback.moveInGap(NOW - 800 * S);
    expect(f.view.playheadUs).toBe(NOW - 895 * S);
    f.playback.moveInGap(NOW - 1_000 * S);
    expect(f.view.playheadUs).toBe(NOW - 1_000 * S);
    // Play uncovers the held picture: the clock shows its time, and nothing moves the playhead in the gap after.
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play');
    expect(f.view).toMatchObject({ kind: 'playing', gap: null, playheadUs: NOW - 800 * S });
    f.playback.moveInGap(NOW - 850 * S);
    expect(f.view).toMatchObject({ kind: 'playing', gap: null, playheadUs: NOW - 800 * S });
    // Each stop in a gap is a new one.
    f.playback.release(NOW - 900 * S, null);
    lane.sought(NOW - 900 * S, NOW - 800 * S, { gap: { ...gap, request: 3 }, gaps: [gap] });
    expect(f.view.gap?.id).toBeGreaterThan(id!);
  });

  it('keeps the live picture when live is paused, until the recording has that moment, and calls it a gap only once it never will (30 December 2026)', () => {
    let recording = true;
    const f = fixture(false, { streamAt: () => 'main', subCovers: () => recording, footageCovers: () => recording });
    const at = NOW - 1_500_000;
    /** The answer from a stream that has nothing there: its last picture, hours old. */
    const nothing = (lane: FakeLane) => {
      const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: at - 27_000 * S, end_us: lane.range.end_us };
      lane.sought(at, gap.start_us, { gap, gaps: [gap] });
    };
    f.playback.release(at, null);
    const main = new FakeLane(undefined, 'main');
    f.playback.attach(main);
    // Main stopped with an event, or yesterday: the small stream is asked at once.
    nothing(main);
    expect(f.playback.wantedStream).toBe('sub');
    const sub = new FakeLane(undefined, 'sub');
    f.playback.attach(sub);
    expect(sub.calls).toEqual([`seek ${at}`]);
    // Not there yet either: asked once a second, however often the lane reports.
    nothing(sub);
    sub.report({});
    expect(f.view).toMatchObject({ kind: 'seeking', recordedShown: false, pictureUs: null, playheadUs: at });
    expect(sub.calls).toHaveLength(1);
    f.clock.advance(RECORDER_WAIT_MS);
    sub.report({});
    expect(sub.calls).toHaveLength(2);
    expect(f.view.kind).toBe('seeking');
    sub.sought(at, at, { gap: null, gaps: [] });
    expect(f.view).toMatchObject({ kind: 'paused', recordedShown: true, pictureUs: at });
    expect(f.playback.timers).toBe(0);

    // Going live ends the wait. A camera that isn't recording, or a moment that is too old, has no recording there.
    const wait = () => {
      f.playback.goLive();
      f.playback.suspend();
      f.playback.release(at, null);
      const lane = new FakeLane(undefined, 'sub');
      f.playback.attach(lane);
      nothing(lane);
      return lane;
    };
    const left = wait();
    f.playback.goLive();
    f.clock.advance(RECORDER_WAIT_MS);
    expect(left.calls.filter((call) => call.startsWith('seek '))).toHaveLength(1);
    recording = false;
    wait();
    expect(f.view).toMatchObject({ kind: 'gap', gap: { atUs: at } });
    recording = true;
    f.setNow(at + RECORDER_LAG_US);
    wait();
    expect(f.view).toMatchObject({ kind: 'gap', gap: { atUs: at } });
  });

  /** 30 December 2026: paused, a 4K live picture gave way to the small stream's, all that is recorded between events. */
  it('keeps the live picture it was paused on until the person goes on', () => {
    const f = fixture(), at = NOW - 2 * S;
    const held = () => {
      f.playback.goLive();
      f.playback.suspend();
      f.playback.hold(at, null);
      expect(f.playback.usesLive).toBe(false);
      expect(f.view).toMatchObject({ kind: 'seeking', heldUs: at });
      f.clock.advance(LOADING_AFTER_MS);
      expect(playbackMessage(f.view, NOW, 'UTC')).toBeNull();
      const lane = new FakeLane();
      f.playback.attach(lane);
      return lane;
    };
    // The recording is found under it, and the time stays the picture's own.
    const found = () => {
      const lane = held();
      lane.sought(at, at - 40_000);
      expect(f.view).toMatchObject({ kind: 'paused', recordedShown: true, pictureUs: at - 40_000, playheadUs: at, heldUs: at });
      return lane;
    };
    expect(found().calls).toEqual([`seek ${at}`]);
    for (const on of [() => f.playback.play(), () => f.playback.step('forward'), () => f.playback.release(at - 9 * S, null), () => f.playback.goLive(), () => f.playback.letGo()]) {
      found();
      on();
      expect(f.view.heldUs).toBeNull();
    }
    // Where nothing was recorded it is there all the more, with no word over it.
    f.setNow(at + RECORDER_LAG_US);
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: at - 60 * S, end_us: at + 60 * S };
    held().sought(at, at - 61 * S, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'gap', heldUs: at });
    expect(playbackMessage(f.view, NOW, 'UTC')).toBeNull();
    expect(stillStopOf(f.view, false).kind).toBe('none');
    // Play goes on live from there, as the apps do, and the old recorded picture is never on the screen.
    f.playback.toggle();
    expect(f.view).toMatchObject({ kind: 'live', heldUs: null, recordedShown: false });
    expect(f.playback.usesLive).toBe(true);
    expect(f.turnedLive).toBe(1);
  });

  it('puts the clock on the held picture when a step leaves a paused gap', () => {
    const f = fixture();
    f.playback.release(NOW - 900 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: NOW - 800 * S };
    lane.sought(NOW - 900 * S, NOW - 1_000 * S - 40_000, { gap, gaps: [gap] });
    f.playback.moveInGap(NOW - 905 * S);
    f.playback.step('backward');
    expect(lane.calls.at(-1)).toBe('step backward');
    expect(f.view).toMatchObject({ kind: 'paused', gap: null, playheadUs: NOW - 1_000 * S - 40_000 });
  });

  it('says there is no later footage in a gap after the last recording (an offline camera), and Play does not start', () => {
    const f = fixture();
    // Recording stopped ten minutes ago; the release is five minutes after it. The server's gap runs to the range's end.
    const last = NOW - 600 * S;
    f.playback.release(NOW - 300 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: last, end_us: lane.range.end_us };
    lane.sought(NOW - 300 * S, last - 50_000, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'gap', pictureUs: last - 50_000, gap: { atUs: NOW - 300 * S, nextUs: null, playing: false } });
    expect(playbackMessage(f.view, NOW, 'UTC')).toMatchObject({ kind: 'gap', detail: 'No later footage' });
    f.playback.toggle();
    f.playback.play();
    expect(lane.calls).toEqual([`seek ${NOW - 300 * S}`]);
    expect(f.view.kind).toBe('gap');
    // A gap that ends after now, short of the range's end, has no next footage either.
    f.playback.release(NOW - 200 * S, null);
    const after = { ...gap, request: 3, end_us: NOW + 60 * S };
    lane.sought(NOW - 200 * S, last - 50_000, { gap: after, gaps: [after] });
    expect(f.view).toMatchObject({ kind: 'gap', gap: { nextUs: null } });
  });

  it('shows the next picture, paused, when a seek lands less than GAP_EDGE_US before it', () => {
    const f = fixture();
    const at = NOW - 900 * S;
    f.playback.release(at, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: at + GAP_EDGE_US - 1 };
    lane.sought(at, gap.end_us, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: gap.end_us, playheadUs: gap.end_us, gap: null });
  });

  it('turns to failed when the lane closes with an error while seeking', () => {
    const f = fixture();
    f.playback.release(NOW - 900 * S, null);
    const lane = f.attachNew();
    lane.report({ phase: 'closed', error: 'Archive input reached its byte limit.' });
    expect(f.view).toMatchObject({ kind: 'failed', error: 'Archive input reached its byte limit.', lane: null, recordedShown: false });
    expect(f.playback.timers).toBe(0);
  });

  // 30 December 2026: from far away, an event of the day before was a black picture with "This recording could not be played."
  // after its connection had failed once.
  it('asks again by itself for a recording whose connection fails, and says so only when that takes a while', () => {
    const f = fixture(), at = NOW - 86_400 * S, lost = { phase: 'closed' as const, error: MEDIA_LOST };
    /** The media worker says where the lane stands every 100 ms. */
    const pass = (ms: number, lane: FakeLane) => { for (let t = 0; t < ms; t += 100) { f.clock.advance(100); lane.report({}); } };
    f.playback.playFrom(at, null);
    const lane = f.attachNew();
    lane.report(lost);
    pass(1_000, lane);
    expect(lane.calls).toEqual([`seek ${at}`, `seek ${at}`]);
    expect(lane.follows).toEqual([4, 4]);
    expect(playbackMessage(f.view, NOW, 'UTC')).toMatchObject({ kind: 'loading' });
    pass(9_000, lane);
    expect(lane.calls.length).toBeGreaterThan(3);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: at });
    expect(playbackMessage(f.view, NOW, 'UTC')).toMatchObject({ headline: 'Can’t reach the server.', detail: 'Trying again…' });

    // It is back, and plays as asked. Lost while it plays, it goes on from its picture, which stays.
    lane.sought(at);
    expect(f.view).toMatchObject({ kind: 'playing', recordedShown: true, error: '' });
    lane.report({ phase: 'playing' });
    f.clock.advance(1_000);
    const before = lane.calls.length;
    lane.report(lost);
    pass(1_000, lane);
    expect(lane.calls.slice(before)).toEqual(['play']);
    expect(f.view).toMatchObject({ kind: 'playing', recordedShown: true, pictureUs: at });

    // Paused, its picture stands, and nothing is asked until the next action.
    f.playback.pause();
    const asked = lane.calls.length;
    pass(6_000, lane);
    expect(lane.calls).toHaveLength(asked);
    expect(f.view).toMatchObject({ kind: 'paused', recordedShown: true });
    expect(playbackMessage(f.view, NOW, 'UTC')).toBeNull();
  });

  it('asks a server that could not read the recording twice more before it says so', () => {
    const f = fixture(), at = NOW - 86_400 * S;
    f.playback.release(at, null);
    const lane = f.attachNew();
    f.clock.advance(400);
    for (let tries = 1; tries <= 3; tries++) {
      expect(f.view.kind).toBe('seeking');
      expect(lane.calls).toHaveLength(tries);
      lane.report({ phase: 'closed', error: 'unavailable' });
      f.clock.advance(1_000);
      lane.report({ phase: 'opening', error: '' });
      f.clock.advance(400);
    }
    expect(lane.calls).toHaveLength(3);
    expect(playbackMessage(f.view, NOW, 'UTC')).toMatchObject({ headline: 'This recording could not be played.', detail: 'The server couldn’t open it.' });
  });

  it('stops asking the live view for pictures on a failure while following, or seeking from live', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 20 * S);
    f.playback.toggle();
    lane.report({ liveEdge: true });
    expect(f.view.kind).toBe('following');
    expect(f.playback.usesLive).toBe(true);
    lane.report({ phase: 'closed', error: 'Archive binding expired.' });
    expect(f.view.kind).toBe('failed');
    expect(f.playback.usesLive).toBe(false);

    const g = fixture();
    g.playback.release(NOW - 600 * S, null);
    g.attachNew().report({ phase: 'closed', error: 'Archive binding expired.' });
    expect(g.view.kind).toBe('failed');
    expect(g.live.inUse).toEqual([false]);
  });

  it('makes a new lane for the next release after a failure', () => {
    const f = fixture();
    const first = f.recordedAt(NOW - 600 * S);
    first.report({ phase: 'closed', error: 'Archive binding expired.' });
    expect(f.view).toMatchObject({ kind: 'failed', lane: null });
    f.playback.release(NOW - 300 * S, null);
    expect(f.view).toMatchObject({ kind: 'seeking', lane: 2 });
    expect(first.calls).not.toContain(`seek ${NOW - 300 * S}`);
    const second = f.attachNew();
    expect(first.listening).toBe(false);
    expect(second.calls).toEqual([`seek ${NOW - 300 * S}`]);
    second.sought(NOW - 300 * S);
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 300 * S, error: '' });
  });
});

describe('before the oldest footage', () => {
  it('asks nothing, keeps the live view, and Go to the oldest seeks there', () => {
    const f = fixture();
    const oldest = NOW - 86_400 * S;
    f.playback.release(oldest - 60 * S, oldest);
    expect(f.view).toMatchObject({ kind: 'before-oldest', lane: null, oldestUs: oldest, playheadUs: oldest - 60 * S });
    expect(f.live.inUse).toEqual([]);
    f.playback.release(oldest, oldest);
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${oldest}`]);
  });

  it('drops a seek still to be sent, and pauses behind one pending', () => {
    const f = fixture();
    const oldest = NOW - 86_400 * S;
    // Released from live: the seek waits for its lane; before it is made, a release before the oldest footage.
    f.playback.release(NOW - 600 * S, oldest);
    f.playback.release(oldest - 60 * S, oldest);
    const late = new FakeLane();
    f.playback.attach(late);
    expect(late.calls).toEqual([]);
    expect(f.view.kind).toBe('before-oldest');

    const g = fixture();
    const lane = g.recordedAt(NOW - 600 * S);
    g.playback.release(NOW - 300 * S, oldest);
    expect(g.view.kind).toBe('seeking');
    g.playback.release(oldest - 60 * S, oldest);
    expect(lane.calls).toEqual([`seek ${NOW - 600 * S}`, `seek ${NOW - 300 * S}`, 'pause']);
    // The seek's answer, if it comes, changes nothing.
    lane.sought(NOW - 300 * S);
    expect(g.view).toMatchObject({ kind: 'before-oldest', pictureUs: NOW - 600 * S });
  });

  it('pauses a playing lane', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    f.playback.release(NOW - 90_000 * S, NOW - 86_400 * S);
    expect(lane.calls.slice(-2)).toEqual(['play', 'pause']);
    expect(f.view.kind).toBe('before-oldest');
  });
});

describe('play, pause and step', () => {
  it('plays and pauses by toggle, moving the picture time and the playhead with the lane', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    expect(f.view.kind).toBe('playing');
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 599 * S, sequence: 20 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: NOW - 599 * S, playheadUs: NOW - 599 * S });
    // Moving through a new binding (opening, buffering) is still playing.
    lane.report({ phase: 'opening' });
    lane.report({ phase: 'buffering' });
    expect(f.view.kind).toBe('playing');
    f.playback.toggle();
    expect(lane.calls.slice(-2)).toEqual(['play', 'pause']);
    expect(f.view.kind).toBe('paused');
  });

  it('steps only while paused, and the picture time follows the lane', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.step('forward');
    f.playback.step('backward');
    expect(lane.calls.slice(1)).toEqual(['step forward', 'step backward']);
    lane.report({ phase: 'paused', displayed: { ptsUs: NOW - 600 * S + 50_000, sequence: 2 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 600 * S + 50_000, playheadUs: NOW - 600 * S + 50_000 });
    f.playback.toggle();
    f.playback.step('forward');
    expect(lane.calls.at(-1)).toBe('play');
  });

  it('plays after the seek when Space came while it was pending', () => {
    const f = fixture();
    f.playback.release(NOW - 600 * S, null);
    f.playback.toggle();
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${NOW - 600 * S}`]);
    lane.sought(NOW - 600 * S);
    expect(lane.calls.at(-1)).toBe('play');
    expect(f.view.kind).toBe('playing');
  });

  it('does nothing while live', () => {
    const f = fixture();
    f.playback.toggle();
    f.playback.step('forward');
    expect(f.views).toEqual([]);
  });
});

describe('gaps while playing', () => {
  it('holds on the picture with the gap message, then plays on', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    const gap = { type: 'gap' as const, request: 3, lane: 1, start_us: NOW - 590 * S, end_us: NOW - 500 * S };
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 591 * S, sequence: 9 }, gap, gaps: [gap] });
    expect(lane.calls.at(-1)).toBe('hold');
    expect(f.view).toMatchObject({ kind: 'gap', gap: { atUs: NOW - 590 * S, nextUs: NOW - 500 * S, playing: true } });
    lane.report({ phase: 'held', displayed: { ptsUs: NOW - 591 * S, sequence: 9 } });
    expect(f.view.kind).toBe('gap');
    f.clock.advance(GAP_NOTICE_MS);
    expect(lane.calls.at(-1)).toBe('play');
    expect(f.view).toMatchObject({ kind: 'playing', gap: null });
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 500 * S, sequence: 1 }, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: NOW - 500 * S });
    expect(lane.calls.filter((call) => call === 'hold')).toHaveLength(1);
  });

  it('stops in a gap with no later footage far from now, and follows into live when it is near now', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    const tail = { type: 'gap' as const, request: 3, lane: 1, start_us: NOW - 590 * S, end_us: lane.range.end_us };
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 591 * S, sequence: 9 }, gap: tail, gaps: [tail] });
    expect(lane.calls.at(-1)).toBe('pause');
    expect(f.view).toMatchObject({ kind: 'gap', gap: { atUs: NOW - 590 * S, nextUs: null, playing: false } });
    expect(f.playback.timers).toBe(0);

    const near = fixture();
    const nearLane = near.recordedAt(NOW - 20 * S);
    near.playback.toggle();
    const edge = { ...tail, start_us: NOW - 5 * S, end_us: nearLane.range.end_us };
    nearLane.report({ phase: 'playing', displayed: { ptsUs: NOW - 6 * S, sequence: 9 }, gaps: [edge] });
    expect(near.view.kind).toBe('following');
    expect(nearLane.calls).not.toContain('hold');
  });

  it('plays on from a paused gap without showing that gap again or holding, and shows the next one', () => {
    const f = fixture();
    // A seek in the earlier half of a gap: the server gives the last picture before it.
    f.playback.release(NOW - 800 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 900 * S, end_us: NOW - 500 * S };
    lane.sought(NOW - 800 * S, NOW - 900 * S - 50_000, { gap, gaps: [gap] });
    expect(f.view).toMatchObject({ kind: 'gap', gap: { nextUs: NOW - 500 * S, playing: false } });
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play');
    // The play's positioning clears the lane's gaps; play then crosses the same gap.
    lane.report({ phase: 'buffering', gap: null, gaps: [] });
    const again = { ...gap, request: 3 };
    lane.report({ phase: 'playing', gap: again, gaps: [again] });
    expect(f.view).toMatchObject({ kind: 'playing', gap: null });
    expect(lane.calls).not.toContain('hold');
    expect(f.playback.timers).toBe(0);
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 500 * S, sequence: 2 } });
    // A later gap is shown as play reaches it.
    const later = { ...gap, request: 3, start_us: NOW - 400 * S, end_us: NOW - 300 * S };
    lane.report({ phase: 'playing', gap: later, gaps: [again, later] });
    expect(lane.calls.at(-1)).toBe('hold');
    expect(f.view).toMatchObject({ kind: 'gap', gap: { atUs: NOW - 400 * S, nextUs: NOW - 300 * S, playing: true } });
  });

  it('pausing during the gap message stops its timer', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    const gap = { type: 'gap' as const, request: 3, lane: 1, start_us: NOW - 590 * S, end_us: NOW - 500 * S };
    lane.report({ phase: 'playing', gaps: [gap] });
    f.playback.toggle();
    expect(f.view.kind).toBe('paused');
    expect(f.playback.timers).toBe(0);
  });
});

describe('long pauses and the end of a binding', () => {
  it('shows nothing when the server closes a paused lane, and the lane resumes by itself on play', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    lane.report({ phase: 'closed', error: 'idle' });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 600 * S });
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play');
    lane.report({ phase: 'opening', error: '' });
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 600 * S + 50_000, sequence: 2 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: NOW - 600 * S + 50_000 });
  });

  it('treats a binding that ended as no change while paused', () => {
    const f = fixture();
    f.recordedAt(NOW - 600 * S);
    f.lanes[0].report({ phase: 'closed', error: 'ended' });
    expect(f.view.kind).toBe('paused');
    expect(f.lanes[0].calls).toEqual([`seek ${NOW - 600 * S}`]);
  });

  it('plays on from a new binding when play ends far from now, and pauses on the last picture when that brings nothing newer', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    const ended = { phase: 'closed' as const, error: 'ended', displayed: { ptsUs: NOW - 500 * S, sequence: 3 } };
    lane.report(ended);
    expect(lane.calls.slice(-2)).toEqual(['play', 'play']);
    expect(f.view.kind).toBe('playing');
    // The status repeats while the new binding opens: nothing more is asked.
    lane.report(ended);
    expect(lane.calls.filter((call) => call === 'play')).toHaveLength(2);
    // It plays on, and ends later: a new binding again.
    lane.report({ phase: 'playing', error: '', displayed: { ptsUs: NOW - 400 * S, sequence: 4 } });
    lane.report({ ...ended, displayed: { ptsUs: NOW - 300 * S, sequence: 9 } });
    expect(lane.calls.filter((call) => call === 'play')).toHaveLength(3);
    // That binding ends on the same picture: no newer footage, so play pauses there.
    lane.report({ phase: 'opening', error: '' });
    lane.report({ ...ended, displayed: { ptsUs: NOW - 300 * S, sequence: 9 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 300 * S });
    expect(lane.calls.filter((call) => call === 'play')).toHaveLength(3);
    expect(f.live.inUse).toEqual([false]);
  });

  it('makes a new lane from the range’s end when play ends with now past the lane’s range, and plays once it is shown', () => {
    const f = fixture();
    f.playback.release(NOW - 600 * S, null);
    const lane = new FakeLane({ start_us: NOW - 86_400 * S, end_us: NOW - 300 * S });
    f.lanes.push(lane);
    f.playback.attach(lane);
    lane.sought(NOW - 600 * S);
    f.playback.toggle();
    lane.report({ phase: 'closed', error: 'ended', displayed: { ptsUs: NOW - 300 * S - 50_000, sequence: 9 } });
    expect(f.view).toMatchObject({ kind: 'seeking', lane: 2, seekUs: NOW - 300 * S });
    const next = f.attachNew();
    expect(next.calls).toEqual([`seek ${NOW - 300 * S}`]);
    next.sought(NOW - 300 * S);
    expect(next.calls.at(-1)).toBe('play');
    expect(f.view.kind).toBe('playing');
  });
});

describe('following into live', () => {
  it('follows at the live edge and turns live at the first live picture later than the recorded one', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 20 * S);
    f.playback.toggle();
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 2 * S, sequence: 40 }, liveEdge: true });
    expect(f.view.kind).toBe('following');
    expect(f.live.inUse).toEqual([false, true]);
    // The paused view's last picture is older, and drawn has not moved: no switch.
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 1.9 * S, sequence: 41 }, liveEdge: true });
    expect(f.view.kind).toBe('following');
    // A new live picture, but not yet later than the recorded one.
    f.live.drawn = 11;
    f.live.lastPtsUs = NOW - 1.95 * S;
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 1.9 * S, sequence: 41 }, liveEdge: true });
    expect(f.view.kind).toBe('following');
    f.live.drawn = 12;
    f.live.lastPtsUs = NOW - 1.8 * S;
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 1.85 * S, sequence: 42 }, liveEdge: true });
    expect(f.view).toMatchObject({ kind: 'live', lane: null, recordedShown: false });
    expect(f.turnedLive).toBe(1);
  });

  it('follows when play comes within FOLLOW_NEAR_US of now, and not before', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 60 * S);
    f.playback.toggle();
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - FOLLOW_NEAR_US - 1, sequence: 2 } });
    expect(f.view.kind).toBe('playing');
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - FOLLOW_NEAR_US, sequence: 3 } });
    expect(f.view.kind).toBe('following');
    expect(f.live.inUse.at(-1)).toBe(true);
    f.live.drawn++;
    f.live.lastPtsUs = NOW - S;
    lane.report({ displayed: { ptsUs: NOW - FOLLOW_NEAR_US + 50_000, sequence: 4 } });
    expect(f.view.kind).toBe('live');
    expect(f.turnedLive).toBe(1);
  });

  it('pausing while following pauses the live view again', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 20 * S);
    f.playback.toggle();
    lane.report({ phase: 'playing', liveEdge: true });
    f.playback.toggle();
    expect(f.view.kind).toBe('paused');
    expect(f.live.inUse).toEqual([false, true, false]);
  });

  it('without following bindings, follows when play ends near now', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 20 * S);
    f.playback.toggle();
    lane.report({ phase: 'closed', error: 'ended', displayed: { ptsUs: NOW - ENDED_NEAR_NOW_US + S, sequence: 9 } });
    expect(f.view.kind).toBe('following');
  });
});

describe('Go live', () => {
  it('turns live at once, keeping the recorded picture until the live view draws', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.goLive();
    expect(lane.calls.at(-1)).toBe('pause');
    expect(f.view).toMatchObject({ kind: 'live', lane: 1, recordedShown: true });
    expect(f.live.inUse).toEqual([false, true]);
    lane.report({});
    expect(f.view.lane).toBe(1);
    f.live.drawn = 11;
    lane.report({});
    expect(f.view).toMatchObject({ kind: 'live', lane: null, recordedShown: false });
    expect(f.playback.timers).toBe(0);
  });

  it('lets the recorded picture go after the wait even if live never draws', () => {
    const f = fixture();
    f.recordedAt(NOW - 600 * S);
    f.playback.goLive();
    f.clock.advance(LIVE_SWITCH_WAIT_MS);
    expect(f.view).toMatchObject({ kind: 'live', lane: null });
  });

  it('keeps a lane with nothing shown, from seeking, until it has answered and the live view draws', () => {
    const f = fixture();
    f.playback.release(NOW - 600 * S, null);
    f.playback.goLive();
    expect(f.view).toEqual(expect.objectContaining({ kind: 'live', lane: 1, recordedShown: false, slow: false }));
    f.clock.advance(LOADING_AFTER_MS);
    expect(f.view.slow).toBe(false);
    // Made after Go live: the seek it was asked for is not sent.
    const lane = f.attachNew();
    lane.status = { ...lane.status, phase: 'opening' };
    expect(lane.calls).toEqual([]);
    f.live.drawn++;
    lane.report({ phase: 'opening' });
    expect(f.view.lane).toBe(1);
    lane.report({ phase: 'paused' });
    expect(f.view).toEqual(expect.objectContaining({ kind: 'live', lane: null }));
    expect(f.playback.timers).toBe(0);
  });

  it('lets a lane that never answers go after the wait', () => {
    const f = fixture();
    f.playback.release(NOW - 600 * S, null);
    f.playback.goLive();
    f.clock.advance(LIVE_SWITCH_WAIT_MS);
    expect(f.view).toEqual(expect.objectContaining({ kind: 'live', lane: null }));
    expect(f.playback.timers).toBe(0);
  });

  it('a release while switching seeks on the kept lane', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.goLive();
    f.playback.release(NOW - 300 * S, null);
    expect(lane.calls.at(-1)).toBe(`seek ${NOW - 300 * S}`);
    expect(f.playback.timers).toBe(1);
    lane.sought(NOW - 300 * S);
    expect(f.view).toMatchObject({ kind: 'paused', lane: 1, recordedShown: true });
    expect(f.live.inUse).toEqual([false, true, false]);
  });
});

describe('the lane and the screen going', () => {
  it('stops hearing a detached lane, and dispose leaves no timer or listener', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.release(NOW - 300 * S, null);
    f.playback.toggle();
    expect(f.playback.timers).toBe(1);
    f.playback.dispose();
    expect(f.playback.timers).toBe(0);
    expect(lane.listening).toBe(false);
    f.playback.release(NOW - 100 * S, null);
    expect(lane.calls.at(-1)).toBe(`seek ${NOW - 300 * S}`);
  });

  it('suspends when the session ends: no lane, nothing pending, the playhead kept for the seek after signing in', () => {
    const f = fixture();
    f.recordedAt(NOW - 600 * S);
    f.playback.release(NOW - 300 * S, null);
    f.playback.toggle();
    f.clock.advance(LOADING_AFTER_MS);
    f.playback.suspend();
    expect(f.view).toMatchObject({ kind: 'paused', lane: null, recordedShown: false, playheadUs: NOW - 300 * S, slow: false, seekUs: null });
    expect(f.playback.timers).toBe(0);
    expect(f.lanes[0].listening).toBe(false);
    f.playback.toggle();
    expect(f.lanes[0].calls).not.toContain('play');
    f.playback.release(NOW - 300 * S, null);
    expect(f.view).toMatchObject({ kind: 'seeking', lane: 2 });
    f.attachNew().sought(NOW - 300 * S);
    expect(f.view).toMatchObject({ kind: 'paused', recordedShown: true });
  });

  it('makes a new lane for a release outside the lane’s range', () => {
    const f = fixture();
    f.playback.release(NOW - 600 * S, null);
    const first = new FakeLane({ start_us: NOW - 3_600 * S, end_us: NOW + 60 * S });
    f.lanes.push(first);
    f.playback.attach(first);
    first.sought(NOW - 600 * S);
    f.playback.release(NOW - 7_200 * S, null);
    expect(f.view).toMatchObject({ kind: 'seeking', lane: 2, recordedShown: false });
    expect(first.calls).toEqual([`seek ${NOW - 600 * S}`]);
    expect(first.listening).toBe(false);
    f.attachNew().sought(NOW - 7_200 * S);
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: NOW - 7_200 * S, recordedShown: true });
  });

  it('suspending while live changes nothing', () => {
    const f = fixture();
    f.playback.suspend();
    expect(f.view.kind).toBe('live');
    expect(f.views).toEqual([]);
  });

  it('gives the open lane’s status for the readout, and none without a lane', () => {
    const f = fixture();
    expect(f.playback.laneStatus).toBeNull();
    const lane = f.recordedAt(NOW - 600 * S);
    lane.report({ repaints: 2 });
    expect(f.playback.laneStatus?.repaints).toBe(2);
    f.playback.detach(lane);
    expect(f.playback.laneStatus).toBeNull();
  });

  it('ignores detaching a lane that is not its own', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.detach(new FakeLane());
    expect(lane.listening).toBe(true);
    f.playback.detach(lane);
    expect(lane.listening).toBe(false);
  });
});

describe('transitions by table', () => {
  type Step = (f: ReturnType<typeof fixture>) => void;
  const fromLive: Step = () => {};
  const seeking: Step = (f) => { f.playback.release(NOW - 600 * S, null); f.attachNew(); };
  const paused: Step = (f) => { f.recordedAt(NOW - 600 * S); };
  const playing: Step = (f) => { f.recordedAt(NOW - 600 * S); f.playback.toggle(); };
  const following: Step = (f) => { f.recordedAt(NOW - 20 * S); f.playback.toggle(); f.lanes[0].report({ liveEdge: true }); };
  const gapPaused: Step = (f) => {
    f.playback.release(NOW - 900 * S, null);
    const lane = f.attachNew();
    const gap = { type: 'gap' as const, request: 2, lane: 1, start_us: NOW - 1_000 * S, end_us: NOW - 800 * S };
    lane.sought(NOW - 900 * S, NOW - 800 * S, { gap, gaps: [gap] });
  };
  const beforeOldest: Step = (f) => { f.playback.release(NOW - 90_000 * S, NOW - 86_400 * S); };
  const states: [string, Step, string][] = [
    ['live', fromLive, 'live'], ['seeking', seeking, 'seeking'], ['paused', paused, 'paused'], ['playing', playing, 'playing'],
    ['following', following, 'following'], ['gap', gapPaused, 'gap'], ['before-oldest', beforeOldest, 'before-oldest'],
  ];
  const actions: [string, Step, Record<string, string>][] = [
    ['toggle', (f) => f.playback.toggle(), {
      live: 'live', seeking: 'seeking', paused: 'playing', playing: 'paused', following: 'paused', gap: 'playing', 'before-oldest': 'before-oldest',
    }],
    ['step', (f) => f.playback.step('forward'), {
      live: 'live', seeking: 'seeking', paused: 'paused', playing: 'playing', following: 'following', gap: 'paused', 'before-oldest': 'before-oldest',
    }],
    ['release', (f) => f.playback.release(NOW - 100 * S, null), {
      live: 'seeking', seeking: 'seeking', paused: 'seeking', playing: 'seeking', following: 'seeking', gap: 'seeking', 'before-oldest': 'seeking',
    }],
    ['drag', (f) => f.playback.dragStart(), {
      live: 'live', seeking: 'paused', paused: 'paused', playing: 'playing', following: 'following', gap: 'gap', 'before-oldest': 'before-oldest',
    }],
    ['go live', (f) => f.playback.goLive(), {
      live: 'live', seeking: 'live', paused: 'live', playing: 'live', following: 'live', gap: 'live', 'before-oldest': 'live',
    }],
  ];
  for (const [action, act, expected] of actions) {
    it.each(states)(`${action} from %s`, (name, setUp, before) => {
      const f = fixture();
      setUp(f);
      expect(f.view.kind).toBe(before);
      act(f);
      expect(f.view.kind).toBe(expected[name]);
    });
  }
});

describe('laneRange', () => {
  const D = 7 * 86_400 * S;
  it('starts at the window holding the time asked, and ends half a window after now (six days at most)', () => {
    const range = laneRange(NOW - 600 * S, NOW, D);
    expect(range.end_us).toBe(NOW + D / 2);
    expect(laneRange(NOW - 600 * S, NOW, 30 * 86_400 * S).end_us).toBe(NOW + 6 * 86_400 * S);
    expect((range.end_us - range.start_us) % D).toBe(0);
    expect(range.start_us).toBeLessThanOrEqual(NOW - 600 * S);
    expect(range.start_us + D).toBeGreaterThan(NOW - 600 * S);
  });

  it('covers a time many windows back, and keeps a short limit’s margin to half of it', () => {
    const at = NOW - 20 * 86_400 * S;
    const range = laneRange(at, NOW, D);
    expect(range.start_us).toBeLessThanOrEqual(at);
    expect(range.start_us + D).toBeGreaterThan(at);
    const hour = 3_600 * S;
    const short = laneRange(NOW - 10 * S, NOW, hour);
    expect(short).toEqual({ start_us: NOW + hour / 2 - hour, end_us: NOW + hour / 2 });
  });

  it('gives a window starting exactly at the time asked when it falls on a window edge', () => {
    const end = NOW + D / 2;
    expect(laneRange(end - 2 * D, NOW, D).start_us).toBe(end - 2 * D);
  });
});

describe('playbackMessage', () => {
  const view = (change: Partial<PlaybackView>): PlaybackView => ({
    kind: 'paused', lane: 1, recordedShown: true, pictureUs: null, playheadUs: null, seekUs: null, slow: false, gap: null,
    oldestUs: null, error: '', heldUs: null, ...change,
  });
  // 2027-01-15 08:00:00 UTC: a time of day that reads the same everywhere the test runs (UTC is given).
  const T = Date.UTC(2027, 0, 15, 8, 0, 0) * 1_000;
  const zone = 'UTC';

  it.each([
    ['paused', view({}), null],
    ['playing', view({ kind: 'playing' }), null],
    ['live', view({ kind: 'live' }), null],
    ['seeking, not yet slow', view({ kind: 'seeking', seekUs: T - 7_200 * S + 10 * S }), null],
    ['seeking, slow', view({ kind: 'seeking', seekUs: T - 7_200 * S + 10 * S, slow: true }),
      { kind: 'loading', headline: 'Loading the picture at 06:00:10…', detail: '' }],
    ['a gap paused in', view({ kind: 'gap', gap: { atUs: T - 600 * S, nextUs: T - 300 * S, playing: false } }),
      { kind: 'gap', headline: 'No recording at 07:50:00', detail: 'Next footage 07:55:00 · press play' }],
    ['a gap played into', view({ kind: 'gap', gap: { atUs: T - 600 * S, nextUs: T - 300 * S, playing: true } }),
      { kind: 'gap', headline: 'No recording at 07:50:00', detail: 'Next footage 07:55:00' }],
    ['a gap with its next footage the next day', view({ kind: 'gap', gap: { atUs: T - 9 * 3_600 * S, nextUs: T - 60 * S, playing: true } }),
      { kind: 'gap', headline: 'No recording at 23:00:00', detail: 'Next footage Today 07:59:00' }],
    ['a gap with no later footage', view({ kind: 'gap', gap: { atUs: T - 600 * S, nextUs: null, playing: false } }),
      { kind: 'gap', headline: 'No recording at 07:50:00', detail: 'No later footage' }],
    ['the lane closed as the camera was disabled', view({ kind: 'failed', error: 'disabled' }),
      { kind: 'failed', headline: 'This recording could not be played.', detail: 'This camera was disabled.' }],
    ['the lane closed as the camera was removed', view({ kind: 'failed', error: 'removed' }),
      { kind: 'failed', headline: 'This recording could not be played.', detail: 'This camera was removed.' }],
    ['before the oldest', view({ kind: 'before-oldest', oldestUs: T - 86_400 * S - 1_800 * S }),
      { kind: 'before-oldest', headline: 'Nothing this far back.', detail: 'Oldest footage: Yesterday 07:30.' }],
    ['failed', view({ kind: 'failed', error: 'The server refused.' }),
      { kind: 'failed', headline: 'This recording could not be played.', detail: 'The server refused.' }],
  ])('%s', (_name, input, expected) => {
    expect(playbackMessage(input, T, zone)).toEqual(expected);
  });
});

describe('playFrom (picking an event)', () => {
  it('seeks to exact start_us and starts playing as soon as its first picture lands, and a second pick plays again from start_us', () => {
    const f = fixture();
    const startUs = NOW - 600 * S;
    f.playback.playFrom(startUs, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: startUs, playheadUs: startUs });
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${startUs}`]);
    lane.sought(startUs, startUs);
    expect(lane.calls).toEqual([`seek ${startUs}`, 'play']);
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: startUs, playheadUs: startUs });

    // Advance playback 5 s later, then pause there (lane still has asked === startUs and the play's positioned count).
    const playTarget = positioned(2, startUs, 1);
    lane.report({ phase: 'playing', asked: startUs, target: playTarget, positioned: 2, displayed: { ptsUs: startUs + 5 * S, sequence: 50 } });
    f.playback.pause();
    lane.report({ phase: 'paused', asked: startUs, target: playTarget, positioned: 2, displayed: { ptsUs: startUs + 5 * S, sequence: 50 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: startUs + 5 * S });

    // Picking the same event again seeks back to startUs, ignores any stale paused status from the prior positioned
    // answer, and plays once the new seek answers with the identical first picture (same ptsUs and sequence).
    f.playback.playFrom(startUs, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: startUs });
    lane.report({ phase: 'paused', asked: startUs, target: playTarget, positioned: 2, displayed: { ptsUs: startUs + 5 * S, sequence: 50 } });
    expect(f.view.kind).toBe('seeking');
    const reseekTarget = positioned(3, startUs, 1);
    lane.report({ phase: 'paused', asked: startUs, target: reseekTarget, positioned: 3, displayed: { ptsUs: startUs, sequence: 1 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: startUs, playheadUs: startUs });
  });

  it('plays when paused during a seek and re-picked to land on the identical picture without seeing positioning', () => {
    const f = fixture();
    const startUs = NOW - 600 * S;
    const frameUs = startUs - 33_000; // covering picture is at or before asked start_us (docs/api.md:197)
    f.playback.playFrom(startUs, NOW - 86_400 * S);
    const lane = f.attachNew();
    // Space pressed before the first picture lands -> stays paused on that first picture.
    f.playback.toggle();
    const req1 = positioned(1, frameUs, 42);
    lane.report({ phase: 'paused', asked: startUs, target: req1, positioned: 1, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: frameUs, playheadUs: frameUs });

    // Pick the same row again: the stale status from positioned 1 is ignored, and the new seek finishing inside one
    // 100 ms sample on the identical picture (same ptsUs and sequence, positioned 2) is accepted and plays.
    f.playback.playFrom(startUs, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: startUs });
    lane.report({ phase: 'paused', asked: startUs, target: req1, positioned: 1, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view.kind).toBe('seeking');
    const req2 = positioned(2, frameUs, 42);
    lane.report({ phase: 'paused', asked: startUs, target: req2, positioned: 2, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: frameUs, playheadUs: frameUs });
    expect(lane.calls.at(-1)).toBe('play');
  });

  it('settles when a drag is released twice on the same snapped event start and lands on the identical picture', () => {
    const f = fixture();
    const snapUs = NOW - 600 * S;
    const frameUs = snapUs - 33_000;
    f.playback.release(snapUs, NOW - 86_400 * S);
    const lane = f.attachNew();
    const req1 = positioned(1, frameUs, 42);
    lane.report({ phase: 'paused', asked: snapUs, target: req1, positioned: 1, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: frameUs });

    // Drag and release again on the exact same snapped time; new seek finishes within one status sample on the same picture.
    f.playback.release(snapUs, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: snapUs });
    lane.report({ phase: 'paused', asked: snapUs, target: req1, positioned: 1, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view.kind).toBe('seeking');
    const req2 = positioned(2, frameUs, 42);
    lane.report({ phase: 'paused', asked: snapUs, target: req2, positioned: 2, displayed: { ptsUs: frameUs, sequence: 42 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: frameUs, playheadUs: frameUs, slow: false });
    expect(f.playback.timers).toBe(0);
  });

  it('plays after an idle close reopens the media channel and restarts request numbers at 2', () => {
    const f = fixture();
    const t1 = NOW - 600 * S;
    const t2 = NOW - 400 * S;
    f.playback.release(t1, NOW - 86_400 * S);
    const lane = f.attachNew();
    const req2First = positioned(2, t1, 10);
    lane.report({ phase: 'paused', asked: t1, target: req2First, positioned: 1, displayed: { ptsUs: t1, sequence: 10 } });
    expect(f.view).toMatchObject({ kind: 'paused', pictureUs: t1 });

    // Server closes the paused lane after 30 s idle.
    lane.report({ phase: 'closed', error: 'idle' });

    // Owner picks a new event; the archive engine opens a fresh MediaChannel whose first playback request is 2 again,
    // while the lane-lifetime positioned count advances from 1 to 2.
    f.playback.playFrom(t2, NOW - 86_400 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: t2 });
    lane.report({ phase: 'opening', target: null, asked: null, error: '' });
    lane.report({ phase: 'paused', target: null, asked: null, error: '' });
    lane.report({ phase: 'positioning', target: null, asked: null, error: '' });
    const req2Reopen = positioned(2, t2, 20);
    lane.report({ phase: 'paused', asked: t2, target: req2Reopen, positioned: 2, displayed: { ptsUs: t2, sequence: 20 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: t2, playheadUs: t2 });
    expect(lane.calls.at(-1)).toBe('play');

    // Also works if the reopen and seek complete inside one status sample without ever seeing target: null.
    f.playback.pause();
    lane.report({ phase: 'paused', asked: t2, target: req2Reopen, positioned: 2, displayed: { ptsUs: t2, sequence: 20 } });
    lane.report({ phase: 'closed', error: 'idle' });
    const t3 = NOW - 300 * S;
    f.playback.playFrom(t3, NOW - 86_400 * S);
    lane.report({ phase: 'paused', asked: t3, target: positioned(2, t3, 30), positioned: 3, displayed: { ptsUs: t3, sequence: 30 } });
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: t3, playheadUs: t3 });
  });

  it('does not play when the event ends at or before the oldest footage', () => {
    const f = fixture();
    const oldest = NOW - 300 * S;
    f.playback.playFrom(oldest - 10 * S, oldest, oldest - 2 * S);
    expect(f.view).toMatchObject({ kind: 'before-oldest', oldestUs: oldest });
    expect(f.lanes).toHaveLength(0);

    // Ends right on the oldest boundary: still before-oldest, not played.
    f.playback.playFrom(oldest - 10 * S, oldest, oldest);
    expect(f.view).toMatchObject({ kind: 'before-oldest', oldestUs: oldest });
    expect(f.lanes).toHaveLength(0);
  });

  it('plays from the oldest footage when an event starts before oldest but runs on into kept footage', () => {
    const f = fixture();
    const oldest = NOW - 300 * S;
    f.playback.playFrom(oldest - 5 * S, oldest, oldest + 15 * S);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: oldest, playheadUs: oldest });
    const lane = f.attachNew();
    expect(lane.calls).toEqual([`seek ${oldest}`]);
    lane.sought(oldest, oldest);
    expect(lane.calls).toEqual([`seek ${oldest}`, 'play']);
    expect(f.view).toMatchObject({ kind: 'playing', pictureUs: oldest, playheadUs: oldest });

    // An active event (endUs === null) that started before oldest also plays from oldest.
    const f2 = fixture();
    f2.playback.playFrom(oldest - 2 * S, oldest, null);
    expect(f2.view).toMatchObject({ kind: 'seeking', seekUs: oldest, playheadUs: oldest });
    const lane2 = f2.attachNew();
    lane2.sought(oldest, oldest);
    expect(f2.view).toMatchObject({ kind: 'playing', pictureUs: oldest, playheadUs: oldest });
  });
});

describe('the stream a seek needs', () => {
  // Sub alone before SPLIT, main alone from it.
  const SPLIT = NOW - 60 * S;
  function streams(subCovers?: (timeUs: number) => boolean) {
    const clock = new FakeClock();
    const playback = new CameraPlayback({
      clock,
      serverNowUs: () => NOW,
      changed: () => {},
      turnedLive: () => {},
      live: { setInUse: () => {}, stats: () => ({ drawn: 10, lastPtsUs: NOW - S }) },
      streamAt: (timeUs) => (timeUs < SPLIT ? 'sub' : 'main'),
      subCovers,
    });
    const lanes: FakeLane[] = [];
    const attachNew = () => {
      const lane = new FakeLane(undefined, playback.wantedStream);
      lanes.push(lane);
      playback.attach(lane);
      return lane;
    };
    return { playback, lanes, attachNew };
  }

  // 26 December 2026: the first event opened, its HD already pruned, showed "Next footage" and a still, and played on a second click.
  it('plays a clip in sub when main, asked before the coverage was in, has nothing left there', () => {
    const at = SPLIT + 10 * S, gap = { start_us: at - 60 * S, end_us: at + 60 * S } as NonNullable<PlaybackStatus['gap']>;
    for (const covers of [true, false]) {
      const { playback, lanes, attachNew } = streams(() => covers);
      playback.playFrom(at, null, at + 10 * S);
      playback.stopAt(at + 10 * S);
      attachNew().sought(at, at - 60 * S, { gap });
      if (!covers) {
        expect(playback.view.kind).toBe('gap');
        continue;
      }
      expect(playback.view.kind).toBe('seeking');
      expect(playback.wantedStream).toBe('sub');
      attachNew().sought(at);
      expect(lanes[1].calls).toContain('play');
      expect(playback.view.kind).toBe('playing');
    }
  });

  // A camera keeps 4K only around events, and a moment of another day said "No recording" though the small
  // stream had it. Played it went on by itself; let go of, or gone to while paused, it stayed.
  it('shows a moment in sub when main has nothing there, paused as well', () => {
    const at = SPLIT + 10 * S, gap = { start_us: at - 60 * S, end_us: at + 60 * S } as NonNullable<PlaybackStatus['gap']>;
    const { playback, attachNew } = streams(() => true);
    playback.release(at, null);
    attachNew().sought(at, at - 60 * S, { gap });
    expect([playback.view.kind, playback.wantedStream]).toEqual(['seeking', 'sub']);
    const sub = attachNew();
    sub.sought(at);
    expect(playback.view).toMatchObject({ kind: 'paused', recordedShown: true });
    expect(sub.calls).not.toContain('play');
    // Nothing in sub either: then it is a gap, and nobody asks again.
    playback.release(at + S, null);
    attachNew().sought(at + S, at - 60 * S, { gap });
    attachNew().sought(at + S, at - 60 * S, { gap });
    expect(playback.view.kind).toBe('gap');
  });

  it('asks for a lane of the stream the first seek needs', () => {
    const { playback, attachNew } = streams();
    playback.release(SPLIT - 10 * S, null);
    expect(playback.wantedStream).toBe('sub');
    const lane = attachNew();
    expect(lane.calls).toEqual([`seek ${SPLIT - 10 * S}`]);
  });

  it('replaces the lane when a seek needs the other stream, and keeps it when it needs the same', () => {
    const { playback, lanes, attachNew } = streams();
    playback.release(SPLIT - 10 * S, null);
    attachNew().sought(SPLIT - 10 * S);
    const lane = playback.view.lane;
    // The same stream: the same lane.
    playback.release(SPLIT - 5 * S, null);
    expect(playback.view.lane).toBe(lane);
    expect(lanes[0].calls.at(-1)).toBe(`seek ${SPLIT - 5 * S}`);
    // Main's time: a new lane, of main, that is asked for it.
    playback.release(SPLIT + 10 * S, null);
    expect(playback.view.lane).not.toBe(lane);
    expect(playback.wantedStream).toBe('main');
    expect(lanes[0].calls.at(-1)).toBe(`seek ${SPLIT - 5 * S}`);
    const next = attachNew();
    expect(next.profile).toBe('main');
    expect(next.calls).toEqual([`seek ${SPLIT + 10 * S}`]);
  });

  it('plays from a time on the stream that time needs', () => {
    const { playback, attachNew } = streams();
    playback.release(SPLIT + 10 * S, null);
    attachNew().sought(SPLIT + 10 * S);
    playback.playFrom(SPLIT - 20 * S, null);
    expect(playback.wantedStream).toBe('sub');
  });

  it('passes forClip to streamAt only for clip starts and playing jumps, never for paused seeks', () => {
    const seen: (boolean | undefined)[] = [];
    const playback = new CameraPlayback({
      clock: new FakeClock(),
      serverNowUs: () => NOW,
      changed: () => {},
      turnedLive: () => {},
      live: { setInUse: () => {}, stats: () => ({ drawn: 10, lastPtsUs: NOW - S }) },
      streamAt: (_timeUs, forClip) => { seen.push(forClip); return 'main'; },
    });
    playback.release(SPLIT + 10 * S, null);
    playback.attach(new FakeLane(undefined, 'main'));
    playback.playFrom(SPLIT + 20 * S, null);
    playback.jump(SPLIT + 30 * S, null);
    playback.release(SPLIT + 40 * S, null);
    expect(seen).toEqual([false, true, true, false]);
  });
});

describe('speed and jumps', () => {
  it('a speed chosen while paused starts play at it; while playing play goes on at it; 1× is the default', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    expect(f.playback.speed).toBe(NORMAL_RATE);
    f.playback.setSpeed(8);
    expect(f.view.kind).toBe('playing');
    expect(lane.calls.at(-1)).toBe('play 8');
    f.playback.setSpeed(64);
    expect(lane.calls.at(-1)).toBe('play 64');
    f.playback.setSpeed(64);
    expect(lane.calls.filter((c) => c === 'play 64')).toHaveLength(1);
    f.playback.pause();
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play 64');
    expect(f.playback.speed).toBe(64);
  });

  it('a speed chosen while live is kept for the next play and starts nothing', () => {
    const f = fixture();
    f.playback.setSpeed(2);
    expect(f.view.kind).toBe('live');
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.toggle();
    expect(lane.calls.at(-1)).toBe('play 2');
  });

  it('a speed chosen while seeking plays once the picture is on screen', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.release(NOW - 500 * S, null);
    f.playback.setSpeed(16);
    expect(f.view.kind).toBe('seeking');
    lane.sought(NOW - 500 * S);
    expect(f.view.kind).toBe('playing');
    expect(lane.calls.at(-1)).toBe('play 16');
  });

  it('play slower than 1× close behind now does not follow into live; 1× does', () => {
    const slow = fixture();
    const lane = slow.recordedAt(NOW - 2 * S);
    slow.playback.setSpeed(1);
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 2 * S + 100_000, sequence: 2 } });
    expect(slow.view.kind).toBe('playing');
    const normal = fixture();
    const other = normal.recordedAt(NOW - 2 * S);
    normal.playback.toggle();
    other.report({ phase: 'playing', displayed: { ptsUs: NOW - 2 * S + 100_000, sequence: 2 } });
    expect(normal.view.kind).toBe('following');
  });

  it('below 1× nothing switches to live by itself: not the live edge, not a lane ending near now, not a gap with nothing after it near now', () => {
    // The live edge.
    const edge = fixture();
    const a = edge.recordedAt(NOW - 20 * S);
    edge.playback.toggle();
    edge.playback.setSpeed(2);
    a.report({ phase: 'playing', displayed: { ptsUs: NOW - 2 * S, sequence: 4 }, liveEdge: true });
    expect(edge.view.kind).toBe('playing');
    expect(edge.live.inUse).toEqual([false]);
    // The lane ended near now (no following bindings): it binds again and plays on at the same speed.
    const ended = fixture();
    const b = ended.recordedAt(NOW - 20 * S);
    ended.playback.toggle();
    ended.playback.setSpeed(2);
    b.report({ phase: 'closed', error: 'ended', displayed: { ptsUs: NOW - ENDED_NEAR_NOW_US + S, sequence: 9 } });
    expect(ended.view.kind).toBe('playing');
    expect(b.calls.at(-1)).toBe('play 2');
    expect(ended.live.inUse).toEqual([false]);
    // A gap with no later footage near now: play stops in it.
    const gap = fixture();
    const c = gap.recordedAt(NOW - 20 * S);
    gap.playback.toggle();
    gap.playback.setSpeed(2);
    const tail = { type: 'gap' as const, request: 3, lane: 1, start_us: NOW - 5 * S, end_us: c.range.end_us };
    c.report({ phase: 'playing', displayed: { ptsUs: NOW - 6 * S, sequence: 9 }, gaps: [tail] });
    expect(gap.view).toMatchObject({ kind: 'gap', gap: { atUs: NOW - 5 * S, nextUs: null, playing: false } });
    expect(gap.live.inUse).toEqual([false]);
  });

  it('slowing below 1× while following cancels the switch to live: play goes on, the live view is let go again', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 20 * S);
    f.playback.toggle();
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 2 * S, sequence: 4 }, liveEdge: true });
    expect(f.view.kind).toBe('following');
    expect(f.live.inUse).toEqual([false, true]);
    f.playback.setSpeed(2);
    expect(f.view.kind).toBe('playing');
    expect(f.live.inUse).toEqual([false, true, false]);
    expect(lane.calls.at(-1)).toBe('play 2');
    // A live picture drawn after that does not turn the screen live.
    f.live.drawn += 5;
    f.live.lastPtsUs = NOW;
    lane.report({ phase: 'playing', displayed: { ptsUs: NOW - 1.9 * S, sequence: 5 }, liveEdge: true });
    expect(f.view.kind).toBe('playing');
    expect(f.turnedLive).toBe(0);
  });

  it('a jump while paused seeks and stays paused; a jump while playing seeks and plays on', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    f.playback.jump(NOW - 630 * S, null);
    expect(f.view).toMatchObject({ kind: 'seeking', seekUs: NOW - 630 * S, playheadUs: NOW - 630 * S });
    lane.sought(NOW - 630 * S);
    expect(f.view.kind).toBe('paused');
    f.playback.toggle();
    expect(f.view.kind).toBe('playing');
    f.playback.jump(NOW - 660 * S, null);
    expect(f.view.kind).toBe('seeking');
    lane.sought(NOW - 660 * S);
    expect(f.view.kind).toBe('playing');
    expect(lane.calls.slice(-2)).toEqual([`seek ${NOW - 660 * S}`, 'play']);
  });

  it('a jump before the oldest footage says so and asks nothing', () => {
    const f = fixture();
    const lane = f.recordedAt(NOW - 600 * S);
    const calls = lane.calls.length;
    f.playback.jump(NOW - 7_200 * S, NOW - 3_600 * S);
    expect(f.view).toMatchObject({ kind: 'before-oldest', oldestUs: NOW - 3_600 * S });
    expect(lane.calls.length).toBe(calls);
  });
});

describe('a clip', () => {
  it('tells its lane that play follows, so what comes after its first picture is on its way; a release does not', () => {
    const f = fixture();
    f.playback.playFrom(NOW - 600 * S, null);
    const lane = f.attachNew();
    lane.sought(NOW - 600 * S);
    expect(lane.calls.at(-1)).toBe('play');
    f.playback.release(NOW - 500 * S, null);
    expect(lane.follows).toEqual([NORMAL_RATE, undefined]);
  });

  it('opens without live pictures in its way, which come if nothing was played after all', () => {
    const f = fixture(true);
    expect(f.live.inUse).toEqual([false]);
    f.playback.playFrom(NOW - 600 * S, null);
    f.attachNew().sought(NOW - 600 * S);
    f.clock.advance(LIVE_HOLD_MS);
    expect(f.live.inUse).toEqual([false]);
    f.playback.goLive();
    expect(f.live.inUse).toEqual([false, true]);
    const none = fixture(true);
    none.clock.advance(LIVE_HOLD_MS);
    expect(none.live.inUse).toEqual([false, true]);
    // At once when the event it was opened for isn't there.
    const gone = fixture(true);
    gone.playback.nothingToOpen();
    expect(gone.live.inUse).toEqual([false, true]);
  });
});
