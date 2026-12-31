import { get } from 'svelte/store';
import { describe, expect, it } from 'vitest';
import type { IncidentItem, IncidentPage, IncidentsQuery } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { GridSteps, stepCameras, steppedCamera, stepScope } from '../src/ui/grid-steps';
import type { OverviewRow } from '../src/ui/timeline/overview-rows';

// ‹ and › of the all-cameras timeline: which cameras and events they go between, and what a step does to the grid.

const S = 1_000_000;
const NOW = 1_000_000 * S;

const incident = (id: string, camera: string, startUs: number, kind = 'object', classes = [1], endUs: number | null = startUs + 10 * S) => ({
  id, camera_id: camera, kind, start_us: startUs, end_us: endUs, activity_start_us: startUs, activity_end_us: startUs + 10 * S,
  track_ids: [], classes: kind === 'object' ? classes : [], zone_ids: [], snapshot: null, motion_peak: null, detector_ran: true,
}) as unknown as IncidentItem;

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

/** A grid over a server that filters by camera, kind and time, as GET /incidents does; replies wait while `hold`. */
function grid(items: readonly IncidentItem[], options: { cameras?: string[]; motion?: boolean } = {}) {
  const at = { timeUs: null as number | null, playing: false, busy: false, shown: true, cameras: options.cameras ?? ['a', 'b'], motion: options.motion ?? false };
  const queries: IncidentsQuery[] = [];
  const visited: string[] = [];
  let release: (() => void) | null = null;
  const control = { hold: false, updated: (): Promise<void> => Promise.resolve(), release: async () => { release?.(); await settle(); } };
  const steps: GridSteps = new GridSteps({
    timeUs: () => at.timeUs,
    nowUs: () => NOW,
    cameras: () => at.cameras,
    includeMotion: () => at.motion,
    parents: () => new Map(),
    fetch: async (query): Promise<Result<IncidentPage>> => {
      queries.push(query);
      if (control.hold) await new Promise<void>((resolve) => { release = resolve; });
      const found = items
        .filter((item) => query.cameras!.split(',').includes(item.camera_id) && query.kinds!.split(',').includes(item.kind))
        .filter((item) => (query.start_us == null || (item.end_us ?? Infinity) > query.start_us) && (query.end_us == null || item.start_us < query.end_us))
        .sort((x, y) => (query.order === 'asc' ? x.start_us - y.start_us : y.start_us - x.start_us));
      return { ok: true, value: { items: found, next_cursor: null } as IncidentPage, headers: new Headers(), status: 200 };
    },
    selectedUs: () => at.timeUs,
    playing: () => at.playing,
    busy: () => at.busy,
    timelineShown: () => at.shown,
    seek: (timeUs) => {
      at.timeUs = timeUs;
      at.playing = false;
      visited.push(timeUs === null ? 'live' : `${get(steps.stepped)!.cameraId}@${timeUs / S}`);
    },
    play: () => { at.playing = true; },
    updated: () => control.updated(),
  });
  return { at, steps, queries, visited, older: () => get(steps.oldest)?.atUs ?? null, control };
}

const EVENTS = [
  incident('one', 'a', 100 * S), incident('motion', 'a', 150 * S, 'motion'), incident('two', 'b', 200 * S, 'object', [2]),
  incident('left', 'b', 250 * S, 'left_object'), incident('three', 'a', 300 * S, 'object', [9999]),
];

describe('a step of the grid', () => {
  it('goes back from live through every camera’s objects, whatever their class, and forward again to live', async () => {
    const { steps, visited, older, queries } = grid(EVENTS);
    for (let i = 0; i < 3; i++) { steps.press('previous'); await settle(); }
    expect(visited).toEqual(['a@300', 'b@200', 'a@100']);
    expect(older()).toBe(100 * S);
    // Nothing older: the grid stays where it is.
    steps.press('previous');
    await settle();
    expect(visited).toHaveLength(3);
    for (let i = 0; i < 3; i++) { steps.press('next'); await settle(); }
    expect(visited.slice(3)).toEqual(['b@200', 'a@300', 'live']);
    expect(new Set(queries.map((query) => `${query.cameras} ${query.kinds}`))).toEqual(new Set(['a,b object']));
  });

  it('stops at plain motion only where it is listed', async () => {
    const { at, steps, visited } = grid(EVENTS, { motion: true });
    at.timeUs = 100 * S;
    steps.press('next');
    await settle();
    expect(visited).toEqual(['a@150']);
  });

  it('leaves out a camera that may not be played back, and asks nothing with none', async () => {
    const only = grid(EVENTS, { cameras: ['a'] });
    only.at.timeUs = 100 * S;
    only.steps.press('next');
    await settle();
    expect(only.visited).toEqual(['a@300']);
    const none = grid(EVENTS, { cameras: [] });
    none.steps.press('previous');
    await settle();
    expect(none.queries).toEqual([]);
    expect(none.visited).toEqual([]);
  });

  it('does nothing when the grid was moved before the answer came', async () => {
    for (const cancelled of [false, true]) {
      const { at, steps, visited, older, control } = grid(EVENTS);
      // The answer lands on the oldest event, so it would both move the grid and say that nothing is older.
      at.timeUs = 200 * S;
      control.hold = true;
      steps.press('previous');
      if (cancelled) steps.cancel();
      await control.release();
      expect(visited).toEqual(cancelled ? [] : ['a@100']);
      expect(older()).toBe(cancelled ? null : 100 * S);
    }
  });

  it('runs presses made while one is being answered, each from the last one’s event', async () => {
    const { steps, visited } = grid(EVENTS);
    steps.press('previous');
    steps.press('previous');
    steps.press('previous');
    await settle();
    await settle();
    expect(visited).toEqual(['a@300', 'b@200', 'a@100']);
  });
});

describe('from live', () => {
  const ongoing = (agoS: number) => incident('now', 'b', NOW - agoS * S, 'object', [1], null);

  it('goes to the newest event’s start, however lately it began', async () => {
    for (const agoS of [0, 2, 60]) {
      const { steps, visited } = grid([...EVENTS, ongoing(agoS)]);
      steps.press('previous');
      await settle();
      expect(visited, `${agoS} s ago`).toEqual([`b@${NOW / S - agoS}`]);
      // From there the one before it, though it began less than 3 s ago.
      steps.press('previous');
      await settle();
      expect(visited[1]).toBe('a@300');
    }
  });

  it('never says that nothing is older', async () => {
    for (const items of [[], [ongoing(2)]]) {
      const { steps, visited, older } = grid(items);
      steps.press('previous');
      await settle();
      expect(visited).toHaveLength(items.length);
      expect(older()).toBeNull();
    }
  });
});

describe('an answer that comes before the screen has told of a change', () => {
  it('says what is oldest of what was asked about, not of what is looked at now', async () => {
    const { at, steps, visited, control } = grid(EVENTS);
    at.timeUs = 200 * S;
    control.hold = true;
    steps.press('previous');
    at.motion = true;
    await control.release();
    expect(get(steps.oldest)).toEqual({ scope: stepScope(['a', 'b'], false), atUs: 100 * S });
    expect(visited).toEqual([]);
  });

  it('does not move a grid that is being arranged or dragged by now, or whose timeline has been closed', async () => {
    for (const change of [{ busy: true }, { shown: false }, {}]) {
      const { at, steps, visited, control } = grid(EVENTS);
      control.hold = true;
      steps.press('previous');
      Object.assign(at, change);
      await control.release();
      expect(visited, JSON.stringify(change)).toEqual(Object.keys(change).length ? [] : ['a@300']);
    }
  });

  it('still steps at a past time with the timeline closed all along', async () => {
    const { at, steps, visited } = grid(EVENTS);
    Object.assign(at, { timeUs: 200 * S, shown: false });
    steps.press('next');
    await settle();
    expect(visited).toEqual(['a@300']);
  });

  it('does not move a grid that is somewhere else by now', async () => {
    const { at, steps, visited, control } = grid(EVENTS);
    at.timeUs = 200 * S;
    control.hold = true;
    steps.press('previous');
    at.timeUs = 400 * S;
    await control.release();
    expect(visited).toEqual([]);
  });
});

it('a press while the playhead is dragged, or while arranging, asks nothing', async () => {
  const { at, steps, visited, queries } = grid(EVENTS);
  at.busy = true;
  steps.press('previous');
  await settle();
  expect(queries).toEqual([]);
  at.busy = false;
  await settle();
  expect(visited).toEqual([]);
});

it('a second › behind one that went live asks nothing and stays live, and a ‹ behind it still steps', async () => {
  const { at, steps, visited, queries } = grid(EVENTS);
  at.timeUs = 300 * S;
  steps.press('next');
  steps.press('next');
  await settle();
  expect(visited).toEqual(['live']);
  expect(queries).toHaveLength(1);

  at.timeUs = 300 * S;
  steps.moved(300 * S);
  steps.press('next');
  steps.press('next');
  steps.press('previous');
  await settle();
  expect(visited.slice(1)).toEqual(['live', 'a@300']);
});

describe('a step while the grid plays', () => {
  /** The screen follows a seek only when the test says so. */
  const slow = (items: readonly IncidentItem[]) => {
    const made = grid(items);
    const waiting: (() => void)[] = [];
    made.control.updated = () => new Promise((resolve) => { waiting.push(resolve); });
    return { ...made, follow: async (seeks = waiting.length) => { waiting.splice(0, seeks).forEach((resolve) => resolve()); await settle(); } };
  };

  it('ends up playing from the last event, also when a second step lands before the screen followed the first', async () => {
    const { at, steps, visited, follow } = slow(EVENTS);
    Object.assign(at, { timeUs: 300 * S, playing: true });
    steps.press('previous');
    steps.press('previous');
    await settle();
    expect(visited).toEqual(['b@200', 'a@100']);
    await follow();
    expect(at).toMatchObject({ timeUs: 100 * S, playing: true });
  });

  it('stays stopped when it is paused, let go of or dragged before the screen followed the step', async () => {
    for (const stop of ['paused', 'cancel', 'busy'] as const) {
      const { at, steps, follow } = slow(EVENTS);
      Object.assign(at, { timeUs: 300 * S, playing: true });
      steps.press('previous');
      await settle();
      if (stop === 'paused') steps.paused(200 * S);
      else if (stop === 'cancel') steps.cancel();
      else at.busy = true;
      await follow();
      expect(at, stop).toMatchObject({ timeUs: 200 * S, playing: false });
    }
  });

  it('plays once the screen has followed the last step, not an earlier one to the same time', async () => {
    const { at, steps, visited, follow } = slow(EVENTS);
    Object.assign(at, { timeUs: 100 * S, playing: true });
    steps.press('next');
    steps.press('previous');
    steps.press('next');
    await settle();
    expect(visited).toEqual(['b@200', 'a@100', 'b@200']);
    await follow(1);
    expect(at.playing).toBe(false);
    await follow();
    expect(at.playing).toBe(true);
  });

  it('stays paused when it was paused, or once the grid has been moved', async () => {
    const paused = slow(EVENTS);
    paused.at.timeUs = 300 * S;
    paused.steps.press('previous');
    await settle();
    await paused.follow();
    expect(paused.at.playing).toBe(false);

    const moved = slow(EVENTS);
    Object.assign(moved.at, { timeUs: 300 * S, playing: true });
    moved.steps.press('previous');
    await settle();
    moved.at.timeUs = 250 * S;
    moved.steps.moved(250 * S);
    await moved.follow();
    expect(moved.at.playing).toBe(false);
    // Nor does a later step start it: whoever moved it had stopped it.
    moved.steps.press('previous');
    await settle();
    await moved.follow();
    expect(moved.at).toMatchObject({ timeUs: 200 * S, playing: false });
  });
});

describe('the event a step landed on', () => {
  async function landed() {
    const made = grid(EVENTS);
    made.at.timeUs = 200 * S;
    made.steps.press('next');
    await settle();
    // The screen tells of the step's own move.
    made.steps.moved(300 * S);
    expect(get(made.steps.stepped)?.cameraId).toBe('a');
    return made;
  }

  it('is let go of by Go live and by a seek, so coming back to its time marks nothing', async () => {
    for (const to of [null, 250 * S]) {
      const { steps } = await landed();
      steps.moved(to);
      expect(get(steps.stepped)).toBeNull();
      steps.moved(305 * S);
      expect(get(steps.stepped)).toBeNull();
    }
  });

  it('stays through a pause, which changes the address but not where the grid is', async () => {
    const { steps } = await landed();
    steps.paused(304 * S);
    steps.moved(304 * S);
    expect(get(steps.stepped)?.cameraId).toBe('a');
  });

  it('is let go of when what a step looks at, or who is signed in, changes', async () => {
    const { steps } = await landed();
    steps.changed();
    expect(get(steps.stepped)).toBeNull();
  });

  it('is let go of by a step that goes live', async () => {
    const { steps, visited } = await landed();
    steps.press('next');
    await settle();
    expect(visited.at(-1)).toBe('live');
    expect(get(steps.stepped)).toBeNull();
  });
});

it('steps over the rows that can be played back, Hidden and Disabled ones included, never a divider', () => {
  const row = (id: string, kind: OverviewRow['kind'], playback: boolean): OverviewRow => ({ id, name: id, kind, playback, offline: false });
  expect(stepCameras([
    row('grid', 'camera', true), row('live-only', 'camera', false), row('divider:h', 'divider', false), row('hidden', 'camera', true),
    row('divider:d', 'divider', false), row('disabled', 'disabled', true),
  ])).toEqual(['grid', 'hidden', 'disabled']);
});

it('marks the event’s camera while the grid’s time is within the event', () => {
  const event = { cameraId: 'a', startUs: 10, endUs: 20 };
  expect([10, 20].map((at) => steppedCamera(event, at))).toEqual(['a', 'a']);
  expect([9, 21, null].map((at) => steppedCamera(event, at))).toEqual([null, null, null]);
  expect(steppedCamera(null, 15)).toBeNull();
});
