import { describe, expect, it } from 'vitest';
import type { BoxFocus, HitAnswer } from '../src/lib/sw/box-paint';
import { BoxHover, boxesDrawable, RECHECK_MS, type BoxLane } from '../src/ui/box-hover';

/** A lane whose boxes are where `at` says, with every focus it was told. */
function lane(at: (x: number, y: number) => string | null) {
  const focus: (BoxFocus | null)[] = [];
  const asks: [number, number][] = [];
  const value: BoxLane = {
    hit: async (x, y) => { asks.push([x, y]); const id = at(x, y); return id ? { kind: 'box', hit: { identity: id, trackId: id } } : { kind: 'miss' }; },
    setFocus: (next) => { focus.push(next); },
  };
  return { value, focus, asks };
}

function clocks() {
  const frames: (() => void)[] = [];
  const timers: { ms: number; run: () => void; cancelled: boolean }[] = [];
  return {
    frames, timers,
    frame: (run: () => void) => { frames.push(run); return () => { frames.splice(frames.indexOf(run), 1); }; },
    after: (ms: number, run: () => void) => { const timer = { ms, run, cancelled: false }; timers.push(timer); return () => { timer.cancelled = true; }; },
    runFrame: async () => { frames.splice(0).forEach((run) => run()); await Promise.resolve(); await Promise.resolve(); },
  };
}

describe('the box under the pointer', () => {
  it('asks once per frame for the latest point, focuses the box it is on, and says when the pointer is over one', async () => {
    const boxes = lane((x) => (x < 0.5 ? 'left' : null));
    const clock = clocks();
    const over: boolean[] = [];
    const hover = new BoxHover({ lane: () => boxes.value, changed: (value) => over.push(value), frame: clock.frame, after: clock.after });
    hover.move(0.1, 0.1);
    hover.move(0.2, 0.2);
    await clock.runFrame();
    expect(boxes.asks).toEqual([[0.2, 0.2]]);
    expect(boxes.focus).toEqual([{ identity: 'left', selected: false }]);
    expect(over).toEqual([true]);
    // The same box again: nothing new drawn.
    hover.move(0.3, 0.3);
    await clock.runFrame();
    expect(boxes.focus).toHaveLength(1);
    hover.move(0.8, 0.3);
    await clock.runFrame();
    expect(boxes.focus).toEqual([{ identity: 'left', selected: false }, null]);
    expect(over).toEqual([true, false]);
  });

  it('asks again while the pointer rests, since boxes move, and lets go when it leaves', async () => {
    let where = 'a';
    const boxes = lane(() => where);
    const clock = clocks();
    const hover = new BoxHover({ lane: () => boxes.value, changed: () => {}, frame: clock.frame, after: clock.after });
    hover.move(0.5, 0.5);
    await clock.runFrame();
    expect(clock.timers.at(-1)?.ms).toBe(RECHECK_MS);
    where = 'b';
    clock.timers.at(-1)!.run();
    await Promise.resolve(); await Promise.resolve();
    expect(boxes.focus.at(-1)).toEqual({ identity: 'b', selected: false });
    hover.leave();
    expect(boxes.focus.at(-1)).toBeNull();
    expect(clock.timers.at(-1)!.cancelled).toBe(true);
  });

  it('takes the focus off the view it was on when another view shows, and focuses nothing without a view', async () => {
    const live = lane(() => 'x');
    const recorded = lane(() => 'x');
    let shown: BoxLane | null = live.value;
    const clock = clocks();
    const hover = new BoxHover({ lane: () => shown, changed: () => {}, frame: clock.frame, after: clock.after });
    hover.move(0.5, 0.5);
    await clock.runFrame();
    shown = recorded.value;
    hover.move(0.5, 0.5);
    await clock.runFrame();
    expect(live.focus).toEqual([{ identity: 'x', selected: false }, null]);
    expect(recorded.focus).toEqual([{ identity: 'x', selected: false }]);
    shown = null;
    hover.move(0.5, 0.5);
    await clock.runFrame();
    expect(recorded.focus.at(-1)).toBeNull();
  });

  it('asks the view that takes over about a pointer that rests, with no move, and nothing after it left', async () => {
    const live = lane(() => 'x');
    const recorded = lane(() => 'x');
    let shown: BoxLane | null = live.value;
    const clock = clocks();
    const hover = new BoxHover({ lane: () => shown, changed: () => {}, frame: clock.frame, after: clock.after });
    hover.move(0.5, 0.5);
    await clock.runFrame();
    // Nothing draws boxes for a moment, then the recording does.
    shown = null;
    hover.redrawn();
    await clock.runFrame();
    expect(live.focus).toEqual([{ identity: 'x', selected: false }, null]);
    shown = recorded.value;
    hover.redrawn();
    await clock.runFrame();
    expect(recorded.asks).toEqual([[0.5, 0.5]]);
    expect(recorded.focus).toEqual([{ identity: 'x', selected: false }]);
    hover.leave();
    hover.redrawn();
    await clock.runFrame();
    expect(recorded.asks).toHaveLength(1);
    expect(recorded.focus.at(-1)).toBeNull();
  });

  it('keeps one hit out at a time: the latest point is asked when the answer comes, and nothing is asked after it leaves', async () => {
    const asks: [number, number][] = [];
    const answers: ((answer: HitAnswer) => void)[] = [];
    const focus: (BoxFocus | null)[] = [];
    const slow: BoxLane = {
      hit: (x, y) => { asks.push([x, y]); return new Promise((done) => answers.push(done)); },
      setFocus: (next) => { focus.push(next); },
    };
    const clock = clocks();
    const hover = new BoxHover({ lane: () => slow, changed: () => {}, frame: clock.frame, after: clock.after });
    hover.move(0.1, 0.1);
    await clock.runFrame();
    hover.move(0.2, 0.2);
    await clock.runFrame();
    hover.move(0.3, 0.3);
    await clock.runFrame();
    expect(asks).toEqual([[0.1, 0.1]]);
    // The first answer is drawn, and the latest point is asked at once, with no resting poll in between.
    answers.shift()!({ kind: 'box', hit: { identity: 'a', trackId: 'a' } });
    await Promise.resolve(); await Promise.resolve();
    expect(focus).toEqual([{ identity: 'a', selected: false }]);
    expect(asks).toEqual([[0.1, 0.1], [0.3, 0.3]]);
    expect(clock.timers.filter((timer) => !timer.cancelled)).toHaveLength(0);
    // It leaves while that one is out: its answer is dropped, and a later move waits for it before asking.
    hover.leave();
    hover.move(0.4, 0.4);
    await clock.runFrame();
    expect(asks).toHaveLength(2);
    answers.shift()!({ kind: 'box', hit: { identity: 'b', trackId: 'b' } });
    await Promise.resolve(); await Promise.resolve();
    expect(focus.at(-1)).toBeNull();
    expect(asks).toEqual([[0.1, 0.1], [0.3, 0.3], [0.4, 0.4]]);
  });
});

describe('hover follows what is drawn', () => {
  /** A lane whose answers the test releases by hand. */
  function heldLane() {
    const answers: ((answer: HitAnswer) => void)[] = [];
    const focus: (BoxFocus | null)[] = [];
    const value: BoxLane = { hit: () => new Promise((done) => answers.push(done)), setFocus: (next) => { focus.push(next); } };
    return { value, answers, focus };
  }

  it('a reply held until a still covers the picture sends no focus and leaves no hand, whether or not the screen said so', async () => {
    for (const told of [true, false]) {
      const recorded = heldLane();
      let shown: BoxLane | null = recorded.value;
      const over: boolean[] = [];
      const clock = clocks();
      const hover = new BoxHover({ lane: () => shown, changed: (value) => over.push(value), frame: clock.frame, after: clock.after });
      hover.move(0.5, 0.5);
      await clock.runFrame();
      expect(recorded.answers).toHaveLength(1);
      // The still takes over: the picture no longer draws boxes (the screen's lane is null), and the screen tells the hover.
      shown = null;
      if (told) hover.redrawn();
      recorded.answers.shift()!({ kind: 'box', hit: { identity: 'x', trackId: 'x' } });
      await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
      expect(recorded.focus.filter((focus) => focus !== null), `told: ${told}`).toEqual([]);
      expect(over.includes(true), `told: ${told}`).toBe(false);
      // No resting poll is left asking the covered picture.
      clock.timers.filter((timer) => !timer.cancelled).forEach((timer) => timer.run());
      await clock.runFrame();
      expect(recorded.answers, `told: ${told}`).toHaveLength(0);
    }
  });

  it('keeps the focus it has on an unanswered reply, and stamps each question with the clock', async () => {
    const lane = heldLane();
    const stamps: (number | null)[] = [];
    const stamped: BoxLane = { hit: (x, y, touch, at) => { stamps.push(at); return lane.value.hit(x, y, touch, at); }, setFocus: lane.value.setFocus };
    const clock = clocks();
    const hover = new BoxHover({ lane: () => stamped, changed: () => {}, frame: clock.frame, after: clock.after, now: () => 42 });
    hover.move(0.5, 0.5);
    await clock.runFrame();
    lane.answers.shift()!({ kind: 'box', hit: { identity: 'x', trackId: 'x' } });
    await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
    clock.timers.at(-1)!.run();
    lane.answers.shift()!({ kind: 'unanswered' });
    await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
    expect(lane.focus).toEqual([{ identity: 'x', selected: false }]);
    expect(stamps).toEqual([42, 42]);
  });
});

describe('where the camera screen asks about boxes at all', () => {
  const drawn = { on: true, classes: true, drawnWidth: 960, keyPicturesOnly: false };
  it('only where the renderer draws boxes: on, some class on, the whole picture at least 320 CSS px wide, not key pictures', () => {
    expect(boxesDrawable(drawn)).toBe(true);
    expect(boxesDrawable({ ...drawn, on: false })).toBe(false);
    expect(boxesDrawable({ ...drawn, classes: false })).toBe(false);
    expect(boxesDrawable({ ...drawn, drawnWidth: 319 })).toBe(false);
    expect(boxesDrawable({ ...drawn, drawnWidth: 320 })).toBe(true);
    expect(boxesDrawable({ ...drawn, keyPicturesOnly: true })).toBe(false);
  });
});
