import { describe, expect, it } from 'vitest';
import type { IncidentItem } from '../src/lib/sw/api';
import type { BoxHit, HitAnswer } from '../src/lib/sw/box-paint';
import { BoxPresses, playbackAllowed, pressOutcome, pressScene, PRESS_BUDGET_MS, type PressSceneInput } from '../src/ui/box-press';

/** A clock and timers the test moves by hand. */
function clock() {
  let now = 0;
  const timers: { at: number; run: () => void }[] = [];
  return {
    now: () => now,
    after: (ms: number, run: () => void) => {
      const timer = { at: now + ms, run };
      timers.push(timer);
      return () => { timers.splice(timers.indexOf(timer), 1); };
    },
    advance(ms: number) {
      now += ms;
      for (const timer of timers.filter((t) => t.at <= now)) {
        timers.splice(timers.indexOf(timer), 1);
        timer.run();
      }
    },
    pending: () => timers.length,
  };
}

/** A promise the test settles by hand. */
function held<T>() {
  let settle!: (value: T) => void;
  const promise = new Promise<T>((resolve) => { settle = resolve; });
  return { promise, settle };
}

const boxHit: BoxHit = { identity: 'a', trackId: 'a', ptsUs: 100 };
const box: HitAnswer = { kind: 'box', hit: boxHit };
const miss: HitAnswer = { kind: 'miss' };
const unanswered: HitAnswer = { kind: 'unanswered' };
const item = { id: 'event-a' } as IncidentItem;
/** Lets the promises in hand run their course. */
const flush = async () => { for (let tick = 0; tick < 6; tick++) await Promise.resolve(); };

describe('a press’s life', () => {
  it('ends when a newer press starts or the screen moves on, and aborts its requests', () => {
    const presses = new BoxPresses(clock());
    const first = presses.start();
    expect(first.live).toBe(true);
    const second = presses.start();
    expect(first.live).toBe(false);
    expect(first.signal.aborted).toBe(true);
    expect(second.live).toBe(true);
    presses.end();
    expect(second.live).toBe(false);
    expect(second.signal.aborted).toBe(true);
    // Ending with nothing live is harmless.
    presses.end();
  });

  it('runs out PRESS_BUDGET_MS after its release, by the clock even when its timer is late', () => {
    const time = clock();
    const presses = new BoxPresses(time);
    const press = presses.start();
    time.advance(PRESS_BUDGET_MS - 1);
    expect(press.live).toBe(true);
    time.advance(1);
    expect(press.live).toBe(false);
    expect(press.signal.aborted).toBe(true);
    expect(time.pending()).toBe(0);
    expect(PRESS_BUDGET_MS).toBe(1_500);

    // A timer that has not fired yet: the clock alone ends it.
    const late = { ...time, after: () => () => {} };
    const lazy = new BoxPresses(late).start();
    time.advance(PRESS_BUDGET_MS + 1);
    expect(lazy.live).toBe(false);
  });

  it('a newer press cancels the older one’s budget timer', () => {
    const time = clock();
    const presses = new BoxPresses(time);
    presses.start();
    presses.start();
    expect(time.pending()).toBe(1);
  });
});

describe('a press and the scene it was made in', () => {
  it('ends when the screen moves to another scene, and is kept when it was made in the scene the screen reports', () => {
    const presses = new BoxPresses({ after: () => () => {} });
    const press = presses.start('panel down');
    presses.moved('panel down');
    expect(press.live).toBe(true);
    presses.moved('panel up');
    expect(press.live).toBe(false);
    expect(press.signal.aborted).toBe(true);
    // A second click made after the first one's toggle, before the screen reported it: made in the new scene, kept.
    const second = presses.start('panel up');
    presses.moved('panel up');
    expect(second.live).toBe(true);
  });
});

describe('what a press comes to', () => {
  it('opens the event of the box under it, or toggles the panel with no box or no event', async () => {
    const presses = new BoxPresses(clock());
    expect(await pressOutcome(presses.start(), async () => box, async () => item)).toEqual({ kind: 'open', item });
    expect(await pressOutcome(presses.start(), async () => miss, async () => item)).toEqual({ kind: 'toggle' });
    // No answer from the worker, while the press is live: the plain tap too.
    expect(await pressOutcome(presses.start(), async () => unanswered, async () => item)).toEqual({ kind: 'toggle' });
    expect(await pressOutcome(presses.start(), async () => box, async () => null)).toEqual({ kind: 'toggle' });
    // A lookup that fails is no event.
    expect(await pressOutcome(presses.start(), async () => box, async () => { throw new Error('down'); })).toEqual({ kind: 'toggle' });
  });

  it('does nothing once it has ended, whether the worker or the server answered late', async () => {
    const time = clock();
    const presses = new BoxPresses(time);

    // Ended while the worker was answering, on a box: nothing, and the server is never asked.
    const worker = held<HitAnswer>();
    let asked = 0;
    const first = pressOutcome(presses.start(), () => worker.promise, async () => { asked++; return item; });
    presses.end();
    worker.settle(box);
    expect(await first).toEqual({ kind: 'none' });
    expect(asked).toBe(0);

    // On no box (a confirmed miss) it is a plain tap: a newer press (the second click of two) does not drop its toggle;
    // the budget does.
    const tap = held<HitAnswer>();
    const plain = pressOutcome(presses.start(), () => tap.promise, async () => item);
    presses.start();
    tap.settle(miss);
    expect(await plain).toEqual({ kind: 'toggle' });
    const lateTap = held<HitAnswer>();
    const late = pressOutcome(presses.start(), () => lateTap.promise, async () => item);
    time.advance(PRESS_BUDGET_MS + 1);
    lateTap.settle(miss);
    expect(await late).toEqual({ kind: 'none' });

    // Ended while the server was answering (an event picked from the list): no event opened, and the request is aborted.
    const server = held<IncidentItem | null>();
    let signal: AbortSignal | undefined;
    const second = pressOutcome(presses.start(), async () => box, (_hit, given) => { signal = given; return server.promise; });
    await flush();
    presses.start();
    expect(signal?.aborted).toBe(true);
    server.settle(item);
    expect(await second).toEqual({ kind: 'none' });

    // Past its budget: a late answer opens nothing.
    const slow = held<IncidentItem | null>();
    const third = pressOutcome(presses.start(), async () => box, () => slow.promise);
    time.advance(PRESS_BUDGET_MS + 1);
    slow.settle(item);
    expect(await third).toEqual({ kind: 'none' });
  });

  it('takes no answer for a miss: an ended press whose worker never answered does nothing', async () => {
    const presses = new BoxPresses(clock());
    // A press on a box; the worker is slow past the hit wait, and T closes the panel meanwhile (a new scene ends it).
    const worker = held<HitAnswer>();
    const press = presses.start('panel up');
    const pending = pressOutcome(press, () => worker.promise, async () => item);
    presses.moved('panel down');
    worker.settle(unanswered);
    expect(await pending, 'the panel is not toggled back up').toEqual({ kind: 'none' });
    // Go live from a recorded lane with a hit pending: the lane closes, its hit is unanswered, and the press has ended.
    const closing = held<HitAnswer>();
    const recorded = pressOutcome(presses.start('recorded'), () => closing.promise, async () => item);
    presses.moved('live');
    closing.settle(unanswered);
    expect(await recorded).toEqual({ kind: 'none' });
    // A worker that fails outright is unanswered too.
    expect(await pressOutcome(presses.start(), async () => { throw new Error('gone'); }, async () => item)).toEqual({ kind: 'toggle' });
  });

  it('opens nothing once the session may no longer play this camera, checked again before opening', async () => {
    const presses = new BoxPresses(clock());
    let may = true;
    const server = held<IncidentItem | null>();
    const pending = pressOutcome(presses.start(), async () => box, () => server.promise, () => may);
    await flush();
    may = false;
    server.settle(item);
    expect(await pending).toEqual({ kind: 'none' });
    // Not allowed by the time the worker answers: the server is never asked.
    let asked = 0;
    expect(await pressOutcome(presses.start(), async () => box, async () => { asked++; return item; }, () => false)).toEqual({ kind: 'none' });
    expect(asked).toBe(0);
  });
});

describe('the scene a press is made in', () => {
  const base: PressSceneInput = {
    selectedEvent: null, live: false, seekUs: null, lane: 3, recordedShown: true, cameraId: 'cam', panelUp: false,
    signedIn: true, steps: 0, stillShown: false, mayOpen: true,
  };
  it('changes with a frame step, a still taking over and the grants going stale, and ends a press made before', async () => {
    for (const changed of [{ steps: 1 }, { stillShown: true }, { mayOpen: false }, { selectedEvent: 'e' }, { lane: 4 }, { panelUp: true }]) {
      expect(pressScene({ ...base, ...changed }), JSON.stringify(changed)).not.toBe(pressScene(base));
      const presses = new BoxPresses(clock());
      const server = held<IncidentItem | null>();
      const press = presses.start(pressScene(base));
      const pending = pressOutcome(press, async () => box, () => server.promise);
      await flush();
      presses.moved(pressScene({ ...base, ...changed }));
      expect(press.signal.aborted).toBe(true);
      server.settle(item);
      expect(await pending, JSON.stringify(changed)).toEqual({ kind: 'none' });
    }
    // Playback's own progress is no part of the scene: a playing picture ends no press.
    expect(pressScene({ ...base })).toBe(pressScene(base));
  });

  it('a genuine off-box tap made before a frame step still toggles, as a plain tap', async () => {
    const presses = new BoxPresses(clock());
    const worker = held<HitAnswer>();
    const pending = pressOutcome(presses.start(pressScene(base)), () => worker.promise, async () => item);
    presses.moved(pressScene({ ...base, steps: 1 }));
    worker.settle(miss);
    expect(await pending).toEqual({ kind: 'toggle' });
  });
});

describe('who a press may open an event for', () => {
  it('only a session with the playback grant for this camera, or an admin', () => {
    const grant = (camera_id: string, live: boolean, playback: boolean) => ({ camera_id, live, playback });
    expect(playbackAllowed({ role: 'admin', grants: [] }, 'cam')).toBe(true);
    expect(playbackAllowed({ role: 'viewer', grants: [grant('cam', true, true)] }, 'cam')).toBe(true);
    expect(playbackAllowed({ role: 'viewer', grants: [grant('cam', false, true)] }, 'cam')).toBe(true);
    // Live only, a grant for another camera, no grants, or no session: the press is the plain tap.
    expect(playbackAllowed({ role: 'viewer', grants: [grant('cam', true, false)] }, 'cam')).toBe(false);
    expect(playbackAllowed({ role: 'viewer', grants: [grant('other', true, true)] }, 'cam')).toBe(false);
    expect(playbackAllowed({ role: 'viewer', grants: [] }, 'cam')).toBe(false);
    expect(playbackAllowed(null, 'cam')).toBe(false);
  });

  it('nobody while the grants are not known to be current, an admin included', () => {
    expect(playbackAllowed({ role: 'viewer', grants: [{ camera_id: 'cam', live: true, playback: true }] }, 'cam', false)).toBe(false);
    expect(playbackAllowed({ role: 'admin', grants: [] }, 'cam', false)).toBe(false);
    expect(playbackAllowed({ role: 'admin', grants: [] }, 'cam', true)).toBe(true);
  });
});
