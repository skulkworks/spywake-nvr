// The play bar over recorded footage with the timeline off: the numbers, words and cases it
// shares with the apps, when it shows for a mouse, a finger and a key, and a clip's end.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { PlaybackState, type PlaybackStatus } from '../src/lib/sw/playback';
import { OverlayIdle, OVERLAY_IDLE_MS } from '../src/ui/camera-overlay';
import { CameraPlayback, type RecordedLane } from '../src/ui/camera-playback';
import * as bar from '../src/ui/play-bar';
import { FakeClock } from './camera-fakes';

const shared = JSON.parse(readFileSync(fileURLToPath(new URL('../../shared-fixtures/play-bar.json', import.meta.url)), 'utf8'));

describe('what the web and the apps share', () => {
  it('has the same sizes and words', () => {
    expect({
      height: bar.BAR_HEIGHT_PX, touchHeight: bar.BAR_TOUCH_HEIGHT_PX, inset: bar.BAR_INSET_PX, corner: bar.BAR_CORNER_PX,
      maxWidth: bar.BAR_MAX_WIDTH_PX, minLine: bar.BAR_MIN_LINE_PX, keyStep: bar.BAR_KEY_STEP_S, words: bar.BAR_WORDS,
    }).toEqual({
      height: shared.height, touchHeight: shared.touchHeight, inset: shared.inset, corner: shared.corner,
      maxWidth: shared.maxWidth, minLine: shared.minLine, keyStep: shared.keyStep, words: shared.words,
    });
  });
  it.each(shared.times as [number, string][])('writes %s s as %s', (seconds, text) => expect(bar.clipTime(seconds)).toBe(text));
  it.each(shared.positions as { at: number; length: number; elapsed: number; fraction: number; value: string }[])('at $at of $length: $value', ({ at, length, ...position }) => {
    const { elapsed, fraction, value } = bar.clipPosition(at, length);
    expect(value).toBe(position.value);
    expect(elapsed).toBeCloseTo(position.elapsed, 6);
    expect(fraction).toBeCloseTo(position.fraction, 6);
  });
  it.each(shared.shown as { recorded: boolean; timeline: boolean; still: boolean; bar: boolean }[])('recorded $recorded, timeline $timeline, still $still: $bar', (on) => {
    expect(bar.barHere(on)).toBe(on.bar);
  });
  it.each(shared.buttons as (Parameters<typeof bar.barParts>[0] & { why: string; bar: string[] })[])('has in it, $why: $bar', (on) => {
    expect(bar.barParts(on)).toEqual(on.bar);
  });
  it.each(shared.stops as { why: string; events: boolean; timeline: boolean; at: number; length: number | null; stop: boolean }[])('stops, $why: $stop', (on) => {
    expect(bar.clipStops(on)).toBe(on.stop);
  });
});

describe('when it shows', () => {
  function showing(playing: boolean) {
    const clock = new FakeClock();
    const holds = { held: false };
    const it = new bar.BarShowing(clock, () => {}, () => holds.held);
    it.set({ playing, here: true });
    return { clock, it, holds };
  }

  it('comes up with the buttons for a finger that turned the timeline off, and never for a mouse', () => {
    for (const touch of [true, false]) {
      const clock = new FakeClock(), it = new bar.BarShowing(clock, () => {}, () => false);
      it.set({ playing: true, here: false, touch });
      it.set({ playing: true, here: true, touch });
      expect(it.shown).toBe(touch);
      clock.advance(bar.BAR_IDLE_MS);
      expect(it.shown).toBe(false);
    }
  });

  it('with a mouse, while it is over the picture: 4 s at rest while playing, and gone as it leaves', () => {
    const { clock, it: b } = showing(true);
    expect(b.shown).toBe(false);
    b.move(10, 10);
    expect(b.shown).toBe(true);
    clock.advance(bar.BAR_IDLE_MS - 1);
    b.move(11, 10);
    clock.advance(bar.BAR_IDLE_MS - 1);
    expect(b.shown).toBe(true);
    clock.advance(1);
    expect(b.shown).toBe(false);
    b.move(12, 10);
    b.tell('leave');
    expect(b.shown).toBe(false);
    expect(clock.pending).toBe(0);
  });

  it('paused, it stays under a resting mouse and goes as that leaves', () => {
    const { clock, it: b } = showing(false);
    b.move(10, 10);
    clock.advance(60_000);
    expect(b.shown).toBe(true);
    b.tell('leave');
    expect(b.shown).toBe(false);
  });

  it('goes as a button goes down for a click or a drag, and is back at the next real movement', () => {
    const { it: b } = showing(false);
    b.move(10, 10);
    b.at(10, 10);
    b.tell('press');
    expect(b.shown).toBe(false);
    b.at(40, 40);
    b.move(40, 40);
    expect(b.shown).toBe(false);
    b.move(41, 40);
    expect(b.shown).toBe(true);
  });

  it('a tap shows it and a tap off it hides it; paused it stays, playing it goes by itself', () => {
    const { clock, it: b } = showing(false);
    b.tell('press');
    b.tell('tap-on');
    clock.advance(60_000);
    expect(b.shown).toBe(true);
    b.tell('press');
    b.tell('tap-off');
    expect(b.shown).toBe(false);
    b.set({ playing: true, here: true });
    b.tell('tap-on');
    clock.advance(bar.BAR_IDLE_MS);
    expect(b.shown).toBe(false);
    // The clip ends under a finger.
    b.set({ playing: false, here: true });
    b.tell('press');
    b.tell('ended');
    clock.advance(60_000);
    expect(b.shown).toBe(true);
  });

  it('a finger’s drag hides it and doesn’t bring it up', () => {
    const { it: b } = showing(false);
    b.tell('tap-on');
    b.tell('press');
    expect(b.shown).toBe(false);
  });

  it('a key shows it for 4 s with no pointer about, and a drag on it or the focus in it holds it', () => {
    const { clock, it: b, holds } = showing(false);
    b.tell('key');
    clock.advance(bar.BAR_IDLE_MS - 1);
    expect(b.shown).toBe(true);
    holds.held = true;
    clock.advance(10_000);
    expect(b.shown).toBe(true);
    holds.held = false;
    b.look();
    expect(b.shown).toBe(false);
  });

  it('what a tap showed is over once the timeline comes up or live is back', () => {
    const { it: b } = showing(false);
    b.tell('tap-on');
    b.set({ playing: false, here: false });
    b.set({ playing: false, here: true });
    expect(b.shown).toBe(false);
  });

  it('on a live picture goes 4 s after the mouse rests, and a click or a drag takes it away', () => {
    const clock = new FakeClock(), b = new bar.BarShowing(clock, () => {}, () => false);
    b.set({ playing: true, here: true, live: true, buttons: null });
    expect(b.shown).toBe(false);
    b.move(10, 10);
    expect(b.shown).toBe(true);
    b.tell('press');
    b.tell('release');
    expect(b.shown).toBe(false);
    b.move(11, 10);
    clock.advance(bar.BAR_IDLE_MS);
    expect(b.shown).toBe(false);
  });

  it('on a live picture under a finger comes and goes with the buttons, but not while the finger is down', () => {
    const clock = new FakeClock(), b = new bar.BarShowing(clock, () => {}, () => false);
    const live = (buttons: boolean) => b.set({ playing: true, here: true, live: true, buttons, touch: true });
    live(true);
    clock.advance(60_000);
    expect(b.shown).toBe(true);
    b.tell('press');
    expect(b.shown).toBe(false);
    b.tell('release');
    expect(b.shown).toBe(true);
    live(false);
    expect(b.shown).toBe(false);
    // An event opened from there shows it by itself, as from anywhere.
    b.set({ playing: true, here: true, live: false, buttons: null, touch: true });
    expect(b.shown).toBe(true);
    clock.advance(bar.BAR_IDLE_MS);
    expect(b.shown).toBe(false);
  });

  it('stays while what it saved is said, but a message never brings it up', () => {
    const { clock, it: b } = showing(true);
    b.tell('message');
    expect(b.shown).toBe(false);
    b.move(10, 10);
    b.tell('message');
    b.tell('leave');
    clock.advance(bar.BAR_IDLE_MS);
    expect(b.shown).toBe(true);
    b.tell('message-over');
    expect(b.shown).toBe(false);
  });

  it('a key that pauses the live picture still shows it', () => {
    const clock = new FakeClock(), b = new bar.BarShowing(clock, () => {}, () => false);
    b.set({ playing: true, here: true, live: true });
    b.tell('key');
    b.set({ playing: false, here: true, live: false });
    expect(b.shown).toBe(true);
  });

  it('the buttons go with it on a tap, paused too, and come back on any activity or as play stops', () => {
    const clock = new FakeClock();
    const idle = new OverlayIdle(() => {}, false, clock);
    idle.set({ live: false });
    idle.hide();
    expect(idle.current.shown).toBe(false);
    idle.activity();
    expect(idle.current.shown).toBe(true);
    idle.set({ live: true });
    clock.advance(OVERLAY_IDLE_MS);
    expect(idle.current.shown).toBe(false);
    idle.activity();
    idle.hide();
    idle.set({ live: false });
    expect(idle.current.shown).toBe(true);
  });
});

describe('the clip', () => {
  const S = 1_000_000;
  const clip = bar.openClip('e', { startUs: 100 * S, endUs: 116 * S }, 104 * S, ['vehicle']);

  it('lasts while the playhead is in it, the picture it opened on a little before included', () => {
    expect(bar.outOfClip(clip, 99 * S, true)).toBe(false);
    expect(bar.outOfClip(clip, 92 * S, false)).toBe(false);
    expect(bar.outOfClip(clip, 92 * S, true)).toBe(true);
    expect(bar.outOfClip(clip, 116 * S - 1, false)).toBe(false);
    expect(bar.outOfClip(clip, 116 * S, false)).toBe(true);
  });
  it('has no end while it goes on, and gets one', () => {
    const open = bar.openClip('e', { startUs: 100 * S, endUs: null, active: true }, 100 * S);
    expect(open.endUs).toBeNull();
    expect(bar.outOfClip(open, 900 * S, false)).toBe(false);
    expect(bar.clipWith(open, { startUs: 100 * S, endUs: 130 * S }).endUs).toBe(130 * S);
    expect(bar.clipWith(clip, { startUs: 100 * S, endUs: 116 * S })).toBe(clip);
  });
  it('gives up Go live’s words, then Send a link, then Snapshot, and last the clip’s length, before the line is too short', () => {
    const room = { words: 50, link: 46, snapshot: 46, length: 30 };
    expect([80, 79, 30, 29, -16, -17, -62, -63, -300].map((line) => bar.barGivesUp(line, room))).toEqual([0, 1, 1, 2, 2, 3, 3, 4, 4]);
    // Nobody who may send: Snapshot is next after the words.
    expect(bar.barGivesUp(29, { ...room, link: 0 })).toBe(3);
  });
  it('has the colour of its mark', () => {
    expect(bar.clipColour(['vehicle', 'person'])).toBe('var(--sw-person)');
    expect(bar.clipColour(['left_object'])).toBe('var(--sw-left-object)');
  });
  it('moves on between two reports, waits when none comes, and doesn’t step back for a late one', () => {
    const from = { heardUs: 10 * S, heardMs: 0, rate: 1, drawnUs: 10 * S };
    expect(bar.smoothUs({ ...from, nowMs: 50 })).toBe(10 * S + 50_000);
    expect(bar.smoothUs({ ...from, nowMs: 5_000 })).toBe(10 * S + 250_000);
    expect(bar.smoothUs({ ...from, nowMs: 0, drawnUs: 10 * S + 30_000 })).toBe(10 * S + 30_000);
    expect(bar.smoothUs({ ...from, nowMs: 0, drawnUs: 14 * S })).toBe(10 * S);
  });
});

describe('the clip’s end', () => {
  const S = 1_000_000, NOW = 1_790_000_000 * S, START = NOW - 600 * S, END = START + 16 * S;

  function playing(stopUs: number | null = END) {
    const calls: string[] = [];
    let listener: ((status: PlaybackStatus) => void) | undefined;
    let status: PlaybackStatus = {
      phase: 'paused', displayed: null, target: null, gap: null, gaps: [], error: '', rateQuarters: 4, achieved: 0,
      decoded: 0, preroll: 0, liveEdge: false, repaints: 0, boxes: 0, faint: 0, asked: null, positioned: 0, afterPause: null,
    };
    const lane: RecordedLane = {
      range: { start_us: START - 3_600 * S, end_us: NOW + 3_600 * S },
      get status() { return status; },
      onStatus: (next) => { listener = next; return () => { listener = undefined; }; },
      play: () => calls.push('play'), pause: () => calls.push('pause'), shortPause: () => calls.push('hold'), step: () => {},
      seek: (at) => calls.push(`seek ${at - START}`), scrub: (at) => calls.push(`scrub ${at - START}`),
      stopAt: (at) => calls.push(`stop ${at === null ? at : at - START}`),
    };
    const report = (change: Partial<PlaybackStatus>) => { status = { ...status, ...change }; listener?.(status); };
    const told = { stopped: 0, live: 0 };
    const playback = new CameraPlayback({
      live: { setInUse: () => {}, stats: () => ({ drawn: 0, lastPtsUs: null }) },
      clock: new FakeClock(), serverNowUs: () => NOW, changed: () => {}, turnedLive: () => { told.live++; }, stopped: () => { told.stopped++; },
    });
    playback.stopAt(stopUs);
    playback.playFrom(START, null, END);
    playback.attach(lane);
    const at = (us: number) => ({ displayed: { ptsUs: START + us, sequence: us } });
    report({ phase: 'paused', asked: START, positioned: 1, ...at(0) });
    report({ phase: 'playing', positioned: 2, ...at(5 * S) });
    return { playback, calls, report, told, at };
  }

  it('is told to the lane, which stops there: paused on the last picture', () => {
    const { playback, calls, report, told, at } = playing();
    expect(calls).toEqual([`stop ${16 * S}`, 'seek 0', 'play']);
    report({ phase: 'positioning', stopped: true, ...at(16 * S - 50_000) });
    expect(playback.view.kind).toBe('paused');
    expect(playback.view.pictureUs).toBe(END - 50_000);
    expect(told).toEqual({ stopped: 1, live: 0 });
    // The lane has paused by itself: nothing more is asked of it.
    expect(calls).toHaveLength(3);
  });

  it('is where the recording ends too, with no gap shown', () => {
    const { playback, report, told, at } = playing();
    const gap = { type: 'gap' as const, lane: 1, request: 2, start_us: START + 12 * S, end_us: START + 90 * S } as NonNullable<PlaybackStatus['gap']>;
    report({ gap, gaps: [gap], ...at(11 * S) });
    expect(playback.view.kind).toBe('playing');
    report({ phase: 'buffering', ...at(12 * S - 50_000) });
    expect(playback.view).toMatchObject({ kind: 'paused', gap: null });
    expect(told.stopped).toBe(1);
  });

  it('is never passed into live, and without one play goes on as before', () => {
    const clip = playing();
    clip.report({ liveEdge: true, phase: 'buffering' });
    expect(clip.playback.view.kind).toBe('paused');
    expect(clip.told).toEqual({ stopped: 1, live: 0 });
    const open = playing(null);
    open.report({ liveEdge: true });
    expect(open.playback.view.kind).toBe('following');
  });

  it('the line dragged asks for pictures as it moves, then plays on from where it is let go if it was playing', () => {
    const { playback, calls, report, at } = playing();
    calls.length = 0;
    playback.scrub(START + 8 * S);
    playback.scrub(START + 9 * S);
    report({ phase: 'paused', asked: START + 9 * S, positioned: 3, ...at(7 * S) });
    expect(playback.view).toMatchObject({ kind: 'paused', playheadUs: START + 9 * S, pictureUs: START + 7 * S });
    playback.settle(START + 9 * S, null, true);
    expect(calls).toEqual([`scrub ${8 * S}`, `scrub ${9 * S}`, `seek ${9 * S + 1}`]);
    // The last scrub's answer, come late, is not the seek's.
    report({ positioned: 4 });
    expect(playback.view.kind).toBe('seeking');
    report({ asked: START + 9 * S + 1, positioned: 5, ...at(9 * S) });
    expect(playback.view.kind).toBe('playing');
  });

  it('in the media worker: play pauses at the server with nothing more shown, once', () => {
    const sent: string[] = [];
    const state = new PlaybackState({ start_us: 0, end_us: 100 * S }, 64, {
      send: (action) => { sent.push(action.op); return sent.length; }, barrier: () => {}, finish: () => {}, clockReset: () => {},
    });
    state.open();
    state.play(4, 0);
    state.reply({ type: 'positioned', request: 1, lane: 1, target_us: 0, sequence: 0, preroll_pictures: 0, precision: 'exact' } as Parameters<PlaybackState['reply']>[0]);
    state.stop();
    state.stop();
    expect(sent).toEqual(['play', 'pause']);
    expect([state.mayPresent, state.status.stopped]).toEqual([false, true]);
    state.reply({ type: 'accepted', request: 2 } as Parameters<PlaybackState['reply']>[0]);
    expect(state.status.phase).toBe('paused');
  });
});
