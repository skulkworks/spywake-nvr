// A camera's Camera video group: where each value comes from, the plan
// sheet's request and review, the map from every plan code to Applied, Undone, Not sent and Not known, the preview and
// apply through the save engine (with fake clocks and held answers, never real time), and saving applied values as the
// camera's own against the baseline the person reviewed.
import { afterEach, describe, expect, it, vi } from 'vitest';
import cameraFixture from '../../crates/sw-api/fixtures/camera-put.json';
import planFixture from '../../crates/sw-api/fixtures/video-plan.json';
import type { ApiError, Camera, Item_for_Camera, Item_for_VideoPlan, PlanState, PutCamera, PutPlanVideo, Setting, VideoOutcome } from '../src/lib/sw/api';
import type { Precondition, Result } from '../src/lib/sw/control';
import {
  draftSettings, emptyDraft, estimateText, fieldValues, OUTCOME_OF, ownVideoChange, planReview, planRows, refusalLine, sideBySide,
  readWords, requestedSettings, seenFacts, stateLine, unknownFields, unknownWords, valuesWords, wantedValues, wantedWords, withoutRead, withRead,
  type ReadBack,
} from '../src/ui/settings/camera-video';
import { VideoRuns } from '../src/ui/settings/camera-video-runs';
import { cameraAdapter, type CameraClient } from '../src/ui/settings/camera-writes';
import { ItemWriter, Lifetime, type EngineContext } from '../src/ui/settings/engine';
import { Scope } from '../src/ui/settings/scope';
import { applyLine, applyPlan, previewPlan, type PlanClient } from '../src/ui/settings/video-plan-run';

const CAMERA = '00000000-0000-4000-8000-000000000002';
const plan = planFixture as unknown as Item_for_VideoPlan;
const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const fail = (status: number, code: string): Result<never> => {
  const error: ApiError = { code: code as ApiError['code'], message: 'Refused.' };
  return { ok: false, kind: 'api', code: code as never, error, status };
};
const lost: Result<never> = { ok: false, kind: 'network', message: 'Dropped.' };

/** The fixture plan with this camera's outcome replaced, at `version`, with job `state`. */
function planWith(outcome: Partial<VideoOutcome>, state: Item_for_VideoPlan['value']['state'] = 'complete', version = 3): Item_for_VideoPlan {
  const value = structuredClone(plan.value);
  value.outcomes = [{ ...value.outcomes[0], ...outcome }];
  value.state = state;
  return { id: plan.id, version, value };
}

afterEach(() => {
  vi.useRealTimers();
});

describe('where each value comes from', () => {
  it('a stream with nothing measured shows every value as not known, and none made up', () => {
    expect(seenFacts(null)).toEqual([]);
    expect(seenFacts({})).toEqual([]);
    expect(unknownFields([], null)).toEqual([
      'codec', 'size', 'fps', 'bitrate_bps', 'bitrate_mode', 'quality', 'key_interval_frames', 'smart_codec', 'osd_clock',
      'osd_title', 'time_server',
    ]);
  });

  it('what the stream shows is seen in the stream; its measured bitrate is not the camera’s limit', () => {
    const seen = seenFacts({ codec: 'hevc', width: 3840, height: 2160, fps: 20, bitrate_bps: 6_100_000, median_key_interval_us: 4_000_000 });
    expect(seen.map((fact) => fact.text)).toEqual(['H.265', '3840×2160', '20 fps', 'about 6.1 Mbit/s', 'a key picture every 4 s']);
    const unknown = unknownFields(seen, null);
    expect(unknown).not.toContain('codec');
    expect(unknown).not.toContain('size');
    expect(unknown).not.toContain('fps');
    expect(unknown[0]).toBe('bitrate_bps');
    expect(unknownWords(unknown)).toBe('Bitrate limit, bitrate control and the rest');
  });

  it('a plan’s read-back makes those values known, and only those', () => {
    const read: ReadBack = new Map([['bitrate_bps', { value: 4_000_000, at: 0 }], ['quality', { value: 4, at: 0 }]]);
    const unknown = unknownFields([], read);
    expect(unknown).not.toContain('bitrate_bps');
    expect(unknown).not.toContain('quality');
    expect(unknown).toContain('bitrate_mode');
    expect(valuesWords(new Map([['bitrate_bps', 4_000_000], ['quality', 4]]))).toBe('bitrate limit 4 Mbit/s, quality level 4');
  });

  it('each read-back value keeps the time it was read, and the line says when each was', () => {
    const at = (minutes: number) => Date.UTC(2026, 11, 17, 10, minutes);
    const time = (when: number) => new Date(when).toISOString().slice(11, 16);
    let known = withRead({}, 'main', new Map([['bitrate_bps', 2_000_000]]), at(0));
    // A later preview of another field doesn't move the first one's time.
    known = withRead(known, 'main', new Map([['fps', 15]]), at(5));
    expect(readWords(known.main!, time)).toBe('Read from the camera at 10:00: bitrate limit 2 Mbit/s; at 10:05: frame rate 15 fps.');
    // Values read together are grouped under their one time.
    known = withRead(known, 'main', new Map([['quality', 4]]), at(5));
    expect(readWords(known.main!, time)).toBe('Read from the camera at 10:00: bitrate limit 2 Mbit/s; at 10:05: frame rate 15 fps, quality level 4.');
    // Forgetting one value (an outcome that isn't known) leaves the others' times as they were.
    known = withoutRead(known, 'main', ['fps', 'quality']);
    expect(readWords(known.main!, time)).toBe('Read from the camera at 10:00: bitrate limit 2 Mbit/s.');
    expect(readWords(withoutRead(known, 'main', ['bitrate_bps']).main ?? new Map(), time)).toBeNull();
    // The time server is the camera's own: read on Main, it is known on Sub too, with the same time.
    known = withRead(known, 'main', new Map([['time_server', 'pool.example']]), at(7));
    expect(readWords(known.sub!, time)).toBe('Read from the camera at 10:07: time server pool.example.');
    expect(readWords(withoutRead(known, 'main', ['time_server']).sub ?? new Map(), time)).toBeNull();
  });
});

describe('wanted values', () => {
  it('are named as wishes, grouped by where they were set, and never as the camera’s values', () => {
    expect(wantedWords([])).toBe('');
    expect(wantedWords([
      { field: 'bitrate_bps', text: '3 Mbit/s', from: 'own' }, { field: 'time_server', text: 'pool.example', from: 'default' },
      { field: 'fps', text: '15 fps', from: 'own' },
    ])).toBe('Wanted, as this camera’s own values: bitrate limit 3 Mbit/s, frame rate 15 fps; from Defaults: time server pool.example.');
  });

  it('a size whose width and height come from different places names both', () => {
    const wanted = wantedValues([
      { key: 'width', value: 1920, from: 'own' }, { key: 'height', value: 1080, from: 'default' }, { key: 'fps', value: 15, from: 'preset' },
    ]);
    expect(wanted).toEqual([
      { field: 'size', text: '1920×1080', from: 'own', parts: { width: 'own', height: 'default' } },
      { field: 'fps', text: '15 fps', from: 'preset' },
    ]);
    expect(wantedWords(wanted)).toBe('Wanted, from its preset: frame rate 15 fps; picture size 1920×1080, its width as this camera’s own value and its height from Defaults.');
    // One place for both sides is said once, with that place.
    expect(wantedValues([{ key: 'width', value: 1280, from: 'own' }, { key: 'height', value: 720, from: 'own' }]))
      .toEqual([{ field: 'size', text: '1280×720', from: 'own' }]);
  });
});

describe('the plan sheet’s request', () => {
  it('sends only what was chosen, width and height together, the bitrate in bits a second', () => {
    const draft = { ...emptyDraft(), width: '1920', height: '1080', bitrate: '3', bitrate_mode: 'cbr' as const, osd_clock: 'off' as const };
    expect(draftSettings(draft)).toEqual({
      settings: [
        { key: 'width', value: 1920 }, { key: 'height', value: 1080 }, { key: 'bitrate_bps', value: 3_000_000 },
        { key: 'bitrate_mode', value: 'cbr' }, { key: 'osd_clock', value: false },
      ],
      problems: {},
    });
    expect(draftSettings(emptyDraft()).settings).toEqual([]);
  });

  it('refuses values outside 1.3’s limits, and one side of a size alone', () => {
    const { settings, problems } = draftSettings({ ...emptyDraft(), width: '1920', fps: '0', quality: '70000', key_interval_frames: '0', time_server: 'pool ntp' });
    expect(settings).toEqual([]);
    expect(Object.keys(problems).sort()).toEqual(['fps', 'key_interval_frames', 'quality', 'size', 'time_server']);
  });
});

describe('the plan’s review', () => {
  it('lists each value with the camera’s read-back, or not known when it has none', () => {
    const rows = planRows([
      { requested: { key: 'bitrate_bps', value: 3_000_000 }, current: { key: 'bitrate_bps', value: 4_000_000 }, supported: true },
      { requested: { key: 'width', value: 1280 }, current: null, supported: false },
      { requested: { key: 'height', value: 720 }, current: null, supported: true },
    ]);
    expect(rows).toEqual([
      { key: 'size', name: 'picture size', title: 'Picture size', wanted: '1280×720', now: null, supported: false, same: false },
      { key: 'bitrate_bps', name: 'bitrate limit', title: 'Bitrate limit', wanted: '3 Mbit/s', now: '4 Mbit/s', supported: true, same: false },
    ]);
  });

  it('every field the plan carries is a row, the server’s own additions and unknown keys too', () => {
    // The fake camera has time.example set and NTP off: the server turns NTP on with the time server.
    const fields = [
      { requested: { key: 'time_server', value: 'time.example' }, current: { key: 'time_server', value: 'time.example' }, supported: true },
      { requested: { key: 'time_server_enabled', value: true }, current: { key: 'time_server_enabled', value: false }, supported: true },
      { requested: { key: 'gop_mode', value: 'fixed' }, current: null, supported: true },
    ];
    const rows = planRows(fields);
    expect(rows.map((row) => [row.key, row.title, row.now, row.wanted, row.same])).toEqual([
      ['time_server', 'Time server', 'time.example', 'time.example', true],
      ['time_server_enabled', 'Clock set from the time server', 'off', 'on', false],
      ['gop_mode', 'gop_mode', null, '"fixed"', false],
    ]);
    // The verified outcome names them too.
    const line = stateLine({ state: 'verified', warnings: [], fields }, new Map([['time_server', 'time.example']]), new Map());
    expect(line.text).toBe('Applied. The camera has time server time.example, clock set from the time server on, gop_mode "fixed": the server read it back and checked a fresh sample of its video.');
    // The own-value save stays with the policy's leaves: never `time_server_enabled`.
    const asked = structuredClone(plan);
    asked.value.request.settings = [{ key: 'time_server', value: 'time.example' }, { key: 'time_server_enabled', value: true }];
    expect(requestedSettings(asked)).toEqual([{ key: 'time_server', value: 'time.example' }]);
  });

  it('a key named like an inherited property (constructor, toString) shows by its raw key', () => {
    const rows = planRows([
      { requested: { key: 'constructor', value: 1 }, current: { key: 'constructor', value: 0 }, supported: true },
      { requested: { key: 'toString', value: 'x' }, current: null, supported: true },
    ]);
    expect(rows.map((row) => [row.key, row.name, row.title, row.now, row.wanted])).toEqual([
      ['constructor', 'constructor', 'constructor', '0', '1'],
      ['toString', 'toString', 'toString', null, '"x"'],
    ]);
  });

  it('“already set” compares raw values, and two different values never read the same', () => {
    // The fake camera's 1,024,000 bps cap with 1 Mbit/s typed: a change, shown precisely enough to tell apart.
    const [cap] = planRows([{ requested: { key: 'bitrate_bps', value: 1_000_000 }, current: { key: 'bitrate_bps', value: 1_024_000 }, supported: true }]);
    expect(cap).toMatchObject({ now: '1,024,000 bit/s', wanted: '1,000,000 bit/s', same: false });
    const [fps] = planRows([{ requested: { key: 'fps', value: 12.5 }, current: { key: 'fps', value: 12.504 }, supported: true }]);
    expect(fps.same).toBe(false);
    expect(fps.now).not.toBe(fps.wanted);
    // Equal raw values are already set, in the plain words.
    const [same] = planRows([{ requested: { key: 'bitrate_bps', value: 2_000_000 }, current: { key: 'bitrate_bps', value: 2_000_000 }, supported: true }]);
    expect(same).toMatchObject({ now: '2 Mbit/s', wanted: '2 Mbit/s', same: true });
    const [size] = planRows([
      { requested: { key: 'width', value: 1280 }, current: { key: 'width', value: 1280 }, supported: true },
      { requested: { key: 'height', value: 720 }, current: { key: 'height', value: 720 }, supported: true },
    ]);
    expect(size.same).toBe(true);
  });

  it('says nothing about space when the plan has no estimate', () => {
    expect(estimateText({ before_daily_bytes: null, after_daily_bytes: null })).toBeNull();
    expect(estimateText({ before_daily_bytes: 43_200_000_000 })).toBeNull();
    const review = planReview(planWith({ before_daily_bytes: null, after_daily_bytes: null }, 'pending'), CAMERA);
    expect(review.kind === 'ready' && review.estimate).toBeNull();
  });

  it('gives the plan’s estimate when it has one, with the figure before when it has that too', () => {
    expect(planReview(plan, CAMERA)).toEqual({
      kind: 'ready',
      rows: [{ key: 'bitrate_bps', name: 'bitrate limit', title: 'Bitrate limit', wanted: '3 Mbit/s', now: '4 Mbit/s', supported: true, same: false }],
      estimate: 'About 32.4 GB a day, down from 43.2 GB.',
      warnings: [],
    });
    expect(estimateText({ before_daily_bytes: null, after_daily_bytes: 32_400_000_000 })).toBe('At these values this stream takes about 32.4 GB a day.');
  });

  it('a preview that couldn’t read the camera says why and offers nothing to apply', () => {
    const review = planReview(planWith({ state: 'failed', warnings: ['no_management_address'] }, 'pending'), CAMERA);
    expect(review.kind).toBe('failed');
    expect(review.kind === 'failed' && review.reason).toMatch(/no management address/);
  });
});

describe('every plan code has one outcome', () => {
  const states: PlanState[] = ['ready', 'unsupported', 'stale', 'applying', 'verified', 'failed', 'restored', 'rollback_failed'];

  it('maps each final state of a camera', () => {
    const want: Record<PlanState, string> = {
      verified: 'applied', restored: 'undone', failed: 'not-sent', stale: 'not-sent', unsupported: 'not-sent', ready: 'not-sent',
      rollback_failed: 'not-known', applying: 'not-known',
    };
    for (const state of states) {
      const line = stateLine({ state, warnings: [] }, new Map([['bitrate_bps', 3_000_000]]), new Map([['bitrate_bps', 4_000_000]]));
      expect([state, line.kind]).toEqual([state, want[state]]);
      expect(OUTCOME_OF[`state:${state}`]).toBe(want[state]);
    }
  });

  it('says what the camera has after Applied and after Undone', () => {
    const requested = new Map([['bitrate_bps', 3_000_000]] as const);
    const before = new Map([['bitrate_bps', 4_000_000]] as const);
    expect(stateLine({ state: 'verified', warnings: [] }, requested, before).text)
      .toBe('Applied. The camera has bitrate limit 3 Mbit/s: the server read it back and checked a fresh sample of its video.');
    expect(stateLine({ state: 'restored', warnings: [] }, requested, before).text)
      .toBe('Undone. The camera couldn’t be checked with the new values, so the server put it back to bitrate limit 4 Mbit/s and checked that.');
  });

  it('maps each refusal of the apply to Not sent, and offers a new preview where the camera may have changed', () => {
    const cases: [number, string, boolean][] = [
      [409, 'stale_plan', true], [410, 'expired', true], [409, 'plan_consumed', true], [422, 'unsupported_feature', false],
      [409, 'conflict', true], [404, 'not_found', true], [409, 'camera_disabled', false], [429, 'rate_limited', true], [400, 'malformed', true],
    ];
    for (const [status, code, again] of cases) {
      const line = refusalLine(status, code);
      expect([code, line.kind, !!line.again]).toEqual([code, 'not-sent', again]);
    }
    expect(refusalLine(409, 'plan_consumed').text).toMatch(/already applied by another request/);
  });

  it('a camera that refused the write, or failed before it, is Not sent with the reason', () => {
    const refused = stateLine({ state: 'failed', warnings: ['refused:bitrate_bps'] }, new Map(), new Map());
    expect(refused).toMatchObject({ kind: 'not-sent', text: 'Not sent. The camera refused the change, so it is as it was.' });
    const stale = stateLine({ state: 'stale', warnings: ['camera_settings_changed'] }, new Map(), new Map());
    expect(stale).toMatchObject({ kind: 'not-sent', again: true });
  });
});

/** A fake plan server: answers are queued per call, or held until released. */
class Plans implements PlanClient {
  previews: { body: PutPlanVideo; key: string }[] = [];
  applies: string[] = [];
  reads = 0;
  preview: (() => Promise<Result<Item_for_VideoPlan>>)[] = [];
  apply: (() => Promise<Result<Item_for_VideoPlan>>)[] = [];
  read: (() => Promise<Result<Item_for_VideoPlan>>)[] = [];
  /** Reviewed own-value saves sent (POST /video-plans/{id}/save-own), and their queued answers. */
  ownSaves: { id: string; cameraId: string; version: number; key: string }[] = [];
  ownSave: (() => Promise<Result<Item_for_VideoPlan>>)[] = [];

  saveOwnVideoPlan = (id: string, cameraId: string, version: number, key: string) => {
    this.ownSaves.push({ id, cameraId, version, key });
    return this.ownSave.shift()?.() ?? Promise.resolve(lost);
  };
  planVideo = (body: PutPlanVideo, key: string) => {
    this.previews.push({ body, key });
    return this.preview.shift()?.() ?? Promise.resolve(lost);
  };
  applyVideoPlan = (_id: string, key: string) => {
    this.applies.push(key);
    return this.apply.shift()?.() ?? Promise.resolve(lost);
  };
  videoPlan = () => {
    this.reads++;
    return this.read.shift()?.() ?? Promise.resolve(lost);
  };
}

const held = <T>() => {
  let release!: (value: T) => void;
  const promise = new Promise<T>((done) => { release = done; });
  return { promise, release };
};

function contextFor(life = new Lifetime(), connected = () => true): EngineContext {
  return { connected, lifetime: () => life, timeoutMs: 10_000 };
}

const request: PutPlanVideo = { targets: [{ camera_id: CAMERA, version: 3 }], stream: 'main', settings: [{ key: 'bitrate_bps', value: 3_000_000 }] };

describe('the preview and Apply to Camera', () => {
  it('a preview whose page went before its answer acts on nothing', async () => {
    const plans = new Plans();
    const answer = held<Result<Item_for_VideoPlan>>();
    plans.preview.push(() => answer.promise);
    const life = new Lifetime();
    const result = previewPlan(contextFor(life), plans, request);
    life.end();
    answer.release(ok(plan, 201));
    expect(await result).toEqual({ kind: 'stopped' });
    expect(plans.applies).toEqual([]);
  });

  it('a preview refused because the camera changed says so', async () => {
    const plans = new Plans();
    plans.preview.push(async () => fail(412, 'stale_version'));
    expect(await previewPlan(contextFor(), plans, request)).toEqual({ kind: 'refused', status: 412, code: 'stale_version' });
  });

  it('Applied: the apply is accepted, then the plan is read until its job finishes', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    plans.apply.push(async () => ok(planWith({ state: 'ready' }, 'running', 2), 202));
    plans.read.push(async () => ok(planWith({ state: 'applying' }, 'running', 3)));
    plans.read.push(async () => ok(planWith({ state: 'verified' }, 'complete', 5)));
    let accepted = false;
    const run = applyPlan(contextFor(), plans, plan.id, { onAccepted: () => { accepted = true; } });
    await vi.advanceTimersByTimeAsync(2_500);
    const result = await run;
    expect(accepted).toBe(true);
    expect(plans.reads).toBe(2);
    expect(result.kind).toBe('finished');
    const line = applyLine(result, CAMERA, fieldValues(plan.value.request.settings), new Map());
    expect(line?.kind).toBe('applied');
  });

  it('a stale, expired or used plan is Not sent, and nothing else is sent: no new preview, no second apply', async () => {
    for (const [status, code] of [[409, 'stale_plan'], [410, 'expired'], [409, 'plan_consumed']] as const) {
      const plans = new Plans();
      plans.apply.push(async () => fail(status, code));
      const result = await applyPlan(contextFor(), plans, plan.id);
      expect(result).toEqual({ kind: 'refused', status, code });
      expect(applyLine(result, CAMERA, new Map(), new Map())?.kind).toBe('not-sent');
      expect([plans.applies.length, plans.previews.length, plans.reads]).toEqual([1, 0, 0]);
    }
  });

  it('an apply with no answer is asked again only with its own key, then is Not known', async () => {
    const plans = new Plans();
    plans.apply.push(async () => lost, async () => lost);
    const result = await applyPlan(contextFor(), plans, plan.id);
    expect(result).toEqual({ kind: 'unknown', code: 'client:unclear' });
    expect(plans.applies).toHaveLength(2);
    expect(plans.applies[0]).toBe(plans.applies[1]);
    expect(applyLine(result, CAMERA, new Map(), new Map())?.kind).toBe('not-known');
  });

  it('a lost answer replayed with the same key gives the plan, which is then followed', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    plans.apply.push(async () => lost, async () => ok(planWith({ state: 'restored' }, 'failed', 4), 202));
    const result = await applyPlan(contextFor(), plans, plan.id);
    expect(plans.applies[0]).toBe(plans.applies[1]);
    expect(applyLine(result, CAMERA, new Map(), new Map())?.kind).toBe('undone');
  });

  it('a replay that can’t tell whether the first apply ran (404 after a lost reply) is Not known', async () => {
    const plans = new Plans();
    plans.apply.push(async () => lost, async () => fail(404, 'not_found'));
    const result = await applyPlan(contextFor(), plans, plan.id);
    expect(plans.applies).toHaveLength(2);
    expect(plans.applies[0]).toBe(plans.applies[1]);
    expect(result).toEqual({ kind: 'unknown', code: 'client:unclear' });
    expect(applyLine(result, CAMERA, new Map(), new Map())?.kind).toBe('not-known');
    // A 404 to the first send is an answer: the plan is gone, nothing was sent.
    const first = new Plans();
    first.apply.push(async () => fail(404, 'not_found'));
    expect(applyLine(await applyPlan(contextFor(), first, plan.id), CAMERA, new Map(), new Map())?.kind).toBe('not-sent');
  });

  it('a finished receipt with a target state this version doesn’t know is Not known, with its own line', () => {
    const line = applyLine({ kind: 'finished', plan: planWith({ state: 'paused_by_camera' as PlanState }, 'complete') }, CAMERA, new Map(), new Map());
    expect(line).toMatchObject({ kind: 'not-known', code: 'state:paused_by_camera' });
    expect(line?.text).toMatch(/^Not known\. .+/);
  });

  it('a camera still being changed when the job ended is Not known; one never reached is Not sent', async () => {
    const applying = applyLine({ kind: 'finished', plan: planWith({ state: 'applying' }, 'failed') }, CAMERA, new Map(), new Map());
    expect(applying?.kind).toBe('not-known');
    const ready = applyLine({ kind: 'finished', plan: planWith({ state: 'ready', warnings: [] }, 'failed') }, CAMERA, new Map(), new Map());
    expect(ready?.kind).toBe('not-sent');
    const rollback = applyLine({ kind: 'finished', plan: planWith({ state: 'rollback_failed' }, 'failed') }, CAMERA, new Map(), new Map());
    expect(rollback?.kind).toBe('not-known');
  });

  it('a plan the server no longer has while it runs is Not known', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    plans.apply.push(async () => ok(planWith({ state: 'applying' }, 'running', 2), 202));
    plans.read.push(async () => fail(404, 'not_found'));
    const run = applyPlan(contextFor(), plans, plan.id);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(await run).toEqual({ kind: 'unknown', code: 'client:plan_gone' });
  });

  it('a plan whose end never comes is Not known after the time limit, read only while the socket is up', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    let up = true;
    plans.apply.push(async () => ok(planWith({ state: 'applying' }, 'running', 2), 202));
    for (let i = 0; i < 400; i++) plans.read.push(async () => ok(planWith({ state: 'applying' }, 'running', 2)));
    const run = applyPlan(contextFor(new Lifetime(), () => up), plans, plan.id, { pollMs: 1_000, followMs: 10_000 });
    await vi.advanceTimersByTimeAsync(3_500);
    const before = plans.reads;
    expect(before).toBe(3);
    up = false;
    await vi.advanceTimersByTimeAsync(3_000);
    expect(plans.reads).toBe(before);
    up = true;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(await run).toEqual({ kind: 'unknown', code: 'client:no_end' });
  });

  it('leaving the page while the plan runs stops reading it, and its late answer acts on nothing', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    const life = new Lifetime();
    const answer = held<Result<Item_for_VideoPlan>>();
    plans.apply.push(async () => ok(planWith({ state: 'applying' }, 'running', 2), 202));
    plans.read.push(() => answer.promise);
    const run = applyPlan(contextFor(life), plans, plan.id);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(plans.reads).toBe(1);
    life.end();
    answer.release(ok(planWith({ state: 'verified' }, 'complete', 5)));
    expect(await run).toEqual({ kind: 'stopped' });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(plans.reads).toBe(1);
  });

  it('an apply while the server isn’t answering sends nothing', async () => {
    const plans = new Plans();
    expect(await applyPlan(contextFor(new Lifetime(), () => false), plans, plan.id)).toEqual({ kind: 'offline' });
    expect(plans.applies).toEqual([]);
  });
});

/** The fixture camera on a fake server, with the PUTs it was sent. */
class Cameras implements CameraClient {
  item: { version: number; value: Camera } = { version: 3, value: structuredClone(cameraFixture) as unknown as Camera };
  readonly puts: PutCamera[] = [];
  refuse: Result<never> | null = null;
  /** The camera's GET fails while set; `reads` counts them. */
  unreadable = false;
  reads = 0;
  /** While set, a GET waits for it before it is answered. */
  readGate: Promise<void> | null = null;
  camera = async (): Promise<Result<Item_for_Camera>> => (this.reads++, this.readGate && (await this.readGate), this.unreadable ? lost : ok({ id: CAMERA, version: this.item.version, value: structuredClone(this.item.value) }));
  putCamera = async (_id: string, body: PutCamera, condition: Precondition): Promise<Result<Item_for_Camera>> => {
    this.puts.push(structuredClone(body));
    if (this.refuse) return this.refuse;
    if (!('match' in condition) || condition.match !== `"${this.item.version}"`) {
      return { ok: false, kind: 'api', code: 'stale_version', error: { code: 'stale_version', message: 'Changed.', current_version: this.item.version }, status: 412 };
    }
    this.item = { version: this.item.version + 1, value: { ...this.item.value, ...body } as Camera };
    return this.camera();
  };
  credential = async () => lost;
  putCredential = async () => lost;
}

describe('saving applied values as the camera’s own', () => {
  const context: EngineContext = { connected: () => true };
  const settings = requestedSettings(plan);

  it('saves the plan’s values on the stream it changed, against the baseline the person reviewed', async () => {
    const cameras = new Cameras();
    const writer = new ItemWriter(cameraAdapter(cameras, CAMERA, () => null), context, { version: 3, value: cameras.item.value });
    const baseline = writer.begin();
    const outcome = await writer.save(baseline, ownVideoChange('main', settings));
    expect(outcome.kind).toBe('saved');
    expect(cameras.puts).toHaveLength(1);
    expect(cameras.puts[0].settings.main).toEqual([{ key: 'max_age_us', value: 2_592_000_000_000 }, { key: 'bitrate_bps', value: 3_000_000 }]);
    expect(cameras.puts[0].settings.sub).toEqual([]);
  });

  it('a time server is saved on both streams, since it is the camera’s own', () => {
    const change = ownVideoChange('sub', [{ key: 'time_server', value: 'pool.example' }, { key: 'fps', value: 10 }]);
    const value = change.apply(structuredClone(cameraFixture) as unknown as Camera);
    expect(value.settings.sub).toEqual([{ key: 'fps', value: 10 }, { key: 'time_server', value: 'pool.example' }]);
    expect(value.settings.main).toContainEqual({ key: 'time_server', value: 'pool.example' });
    expect(change.fields).toEqual(['settings.sub.time_server', 'settings.sub.fps', 'settings.main.time_server']);
  });

  it('a 412 for a change elsewhere to another field: one value is sent again on the current item', async () => {
    const cameras = new Cameras();
    const writer = new ItemWriter(cameraAdapter(cameras, CAMERA, () => null), context, { version: 3, value: cameras.item.value });
    const baseline = writer.begin();
    cameras.item = { version: 4, value: { ...cameras.item.value, name: 'Renamed' } };
    const outcome = await writer.save(baseline, ownVideoChange('main', settings));
    expect(outcome.kind).toBe('saved');
    expect(cameras.puts).toHaveLength(2);
    expect(cameras.puts[1].name).toBe('Renamed');
  });

  it('a 412 that moved the same value, or a change of several values, is not saved by itself', async () => {
    const cameras = new Cameras();
    const writer = new ItemWriter(cameraAdapter(cameras, CAMERA, () => null), context, { version: 3, value: cameras.item.value });
    const baseline = writer.begin();
    cameras.item = { version: 4, value: { ...cameras.item.value, settings: { main: [{ key: 'bitrate_bps', value: 5_000_000 }], sub: [] } } };
    expect((await writer.save(baseline, ownVideoChange('main', settings))).kind).toBe('conflict');

    const sized = new Cameras();
    const other = new ItemWriter(cameraAdapter(sized, CAMERA, () => null), context, { version: 3, value: sized.item.value });
    const reviewed = other.begin();
    sized.item = { version: 4, value: { ...sized.item.value, name: 'Renamed' } };
    const size = ownVideoChange('main', [{ key: 'width', value: 1280 }, { key: 'height', value: 720 }]);
    expect((await other.save(reviewed, size)).kind).toBe('review');
    expect(sized.puts).toHaveLength(1);
  });

  it('a refused save is its own outcome', async () => {
    const cameras = new Cameras();
    cameras.refuse = fail(422, 'invalid_value');
    const writer = new ItemWriter(cameraAdapter(cameras, CAMERA, () => null), context, { version: 3, value: cameras.item.value });
    const outcome = await writer.save(writer.begin(), ownVideoChange('main', settings));
    expect(outcome).toMatchObject({ kind: 'refused', status: 422, code: 'invalid_value' });
  });
});

/** The group's runs on a fake plan server and a fake camera server, inside a page scope. */
function groupOn(options: { plans?: Plans; cameras?: Cameras; connected?: () => boolean } = {}) {
  const plans = options.plans ?? new Plans();
  const cameras = options.cameras ?? new Cameras();
  const engine: EngineContext = { connected: options.connected ?? (() => true), timeoutMs: 10_000 };
  const page = new Scope(new Lifetime());
  let changes = 0;
  const runs = new VideoRuns({
    cameraId: CAMERA,
    plans,
    engine,
    writer: (context) => new ItemWriter(cameraAdapter(cameras, CAMERA, () => null), context, { version: cameras.item.version, value: cameras.item.value }),
    canWrite: () => true,
    changed: () => { changes++; },
  });
  return { plans, cameras, page, runs, changes: () => changes };
}

/** The fixture plan for `stream` with `settings` asked for, ready to apply. */
function planFor(stream: 'main' | 'sub', settings: Setting[], id = plan.id): Item_for_VideoPlan {
  const value = structuredClone(plan.value);
  value.request = { ...value.request, stream, settings };
  value.outcomes = [{ ...value.outcomes[0], fields: settings.map((setting) => ({ requested: setting, current: null, supported: true })) }];
  return { id, version: 1, value };
}

/** An own bitrate limit of 5 Mbit/s set on another device meanwhile, which the camera server has now. */
function setElsewhere(group: ReturnType<typeof groupOn>, main: Setting[] = [{ key: 'bitrate_bps', value: 5_000_000 }]) {
  const { version, value } = group.cameras.item;
  group.cameras.item = { version: version + 1, value: { ...value, settings: { ...value.settings, main } } };
}

/** Preview then Apply to Camera of `settings` on `stream`, verified, with what the server's save did: over a change elsewhere, not made. */
async function applied(group: ReturnType<typeof groupOn>, stream: 'main' | 'sub', settings: Setting[], own: VideoOutcome['own_save'] = { result: 'changed_since', leaves: [] }) {
  const asked = planFor(stream, settings);
  group.plans.preview.push(async () => ok(asked, 201));
  group.plans.apply.push(async () => ok({ ...asked, version: 3, value: { ...asked.value, state: 'complete', outcomes: [{ ...asked.value.outcomes[0], state: 'verified', own_save: own }] } }, 202));
  const run = group.runs.open(stream, group.page)!;
  await group.runs.preview(run, settings);
  await group.runs.apply(run, asked);
  return run;
}

describe('the group’s runs', () => {
  it('Applied: the outcome line, then what the server’s save did, and the run’s scope stays for its line', async () => {
    vi.useFakeTimers();
    const { plans, cameras, page, runs } = groupOn();
    plans.preview.push(async () => ok(plan, 201));
    plans.apply.push(async () => ok(planWith({ state: 'verified', own_save: { result: 'saved', version: 4 } }, 'complete', 4), 202));
    const run = runs.open('main', page)!;
    expect((await runs.preview(run, request.settings)).kind).toBe('plan');
    const done = runs.apply(run, plan);
    expect(runs.lines.main?.outcome).toBe('applying');
    expect(runs.busy).toBe(true);
    await done;
    expect(runs.lines.main?.outcome).toMatchObject({ kind: 'applied' });
    expect(runs.lines.main?.own).toMatchObject({ saved: true });
    expect(cameras.puts).toEqual([]);
    expect(runs.busy).toBe(false);
  });

  it('two activations of Apply before the first request settles send one apply, and only it writes the line', async () => {
    const { plans, page, runs } = groupOn();
    const answer = held<Result<Item_for_VideoPlan>>();
    plans.apply.push(() => answer.promise, async () => fail(409, 'plan_consumed'));
    const run = runs.open('main', page)!;
    const first = runs.apply(run, plan);
    const second = runs.apply(run, plan);
    await second;
    expect(plans.applies).toHaveLength(1);
    expect(runs.lines.main?.outcome).toBe('applying');
    answer.release(fail(410, 'expired'));
    await first;
    expect(plans.applies).toHaveLength(1);
    expect(runs.lines.main?.outcome).toMatchObject({ code: 'http:410:expired' });
  });

  it('Not sent saves nothing and ends the run', async () => {
    const { plans, cameras, page, runs } = groupOn();
    plans.apply.push(async () => fail(410, 'expired'));
    const run = runs.open('main', page)!;
    await runs.apply(run, plan);
    expect(runs.lines.main?.outcome).toMatchObject({ kind: 'not-sent', code: 'http:410:expired' });
    expect(cameras.puts).toEqual([]);
    expect(run.scope.alive).toBe(false);
  });
});

describe('a save belongs to its verified run', () => {
  it('an address changed while the apply is followed: its outcome is still shown, and nothing read on the old one is', async () => {
    vi.useFakeTimers();
    const group = groupOn();
    const asked = planFor('main', [{ key: 'bitrate_bps', value: 2_000_000 }]);
    group.plans.preview.push(async () => ok(asked, 201));
    group.plans.apply.push(async () => ok({ ...asked, version: 2, value: { ...asked.value, state: 'running', outcomes: [{ ...asked.value.outcomes[0], state: 'applying' }] } }, 202));
    group.plans.read.push(async () => ok({ ...asked, version: 4, value: { ...asked.value, state: 'complete', outcomes: [{ ...asked.value.outcomes[0], state: 'verified', own_save: { result: 'address_changed' } }] } }));
    const run = group.runs.open('main', group.page)!;
    await group.runs.preview(run, asked.value.request.settings as Setting[]);
    const done = group.runs.apply(run, asked);
    await vi.advanceTimersByTimeAsync(10);
    const item = group.cameras.item;
    group.runs.observe({ version: item.version + 1, value: { ...item.value, endpoints: { ...item.value.endpoints, main: 'rtsp://127.0.0.1:9/other' } } });
    await vi.advanceTimersByTimeAsync(1_000);
    await done;
    expect(group.runs.busy).toBe(false);
    expect(group.runs.lines.main?.outcome).toMatchObject({ kind: 'applied' });
    expect(group.runs.lines.main?.own?.text).toMatch(/address/);
    expect(group.cameras.puts).toEqual([]);
    // The Applied values were read on the old addresses, so they aren't shown as read from this camera.
    expect(group.runs.readBack.main?.has('bitrate_bps')).toBeFalsy();
  });

  it('a change of the camera’s management or stream address retires the review; a rename doesn’t', async () => {
    const group = groupOn();
    await applied(group, 'main', [{ key: 'bitrate_bps', value: 2_000_000 }]);
    const item = group.cameras.item;
    group.runs.observe({ version: item.version + 1, value: { ...item.value, name: 'Renamed' } });
    expect(group.runs.lines.main?.own?.action?.label).toBe('Review Changes');
    group.runs.observe({ version: item.version + 2, value: { ...item.value, name: 'Renamed', endpoints: { ...item.value.endpoints, main: 'rtsp://127.0.0.1:9/other' } } });
    expect(group.runs.lines.main?.own?.action).toBeUndefined();
    expect(group.runs.lines.main?.own?.text).toMatch(/address/);
    group.runs.ownAction('main');
    expect(group.runs.reviewing).toBeNull();
  });

  it('a review kept as it is saves nothing and offers nothing more', async () => {
    const group = groupOn();
    await applied(group, 'main', [{ key: 'bitrate_bps', value: 2_000_000 }]);
    group.runs.ownAction('main');
    await group.runs.closeReview(false);
    expect(group.plans.ownSaves).toEqual([]);
    expect(group.runs.lines.main?.own?.action).toBeUndefined();
    expect(group.runs.lines.main?.own?.text).toMatch(/kept/);
  });
});

describe('the follow ends at its deadline, and scopes end with their runs', () => {
  it('a read out when the time runs out is abandoned: its later Applied answer is Not known, and starts no own-value save', async () => {
    vi.useFakeTimers();
    const plans = new Plans();
    const answer = held<Result<Item_for_VideoPlan>>();
    plans.apply.push(async () => ok(planWith({ state: 'applying' }, 'running', 2), 202));
    plans.read.push(() => answer.promise);
    const run = applyPlan(contextFor(), plans, plan.id, { pollMs: 1_000, followMs: 1_500 });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(plans.reads).toBe(1);
    let result: unknown = null;
    void run.then((value) => { result = value; });
    await vi.advanceTimersByTimeAsync(600);
    expect(result).toEqual({ kind: 'unknown', code: 'client:no_end' });
    answer.release(ok(planWith({ state: 'verified' }, 'complete', 5)));
    await vi.advanceTimersByTimeAsync(5_000);
    expect(result).toEqual({ kind: 'unknown', code: 'client:no_end' });
    expect(plans.reads).toBe(1);
  });

  it('a saved run’s scope ends; the group’s teardown ends every scope it holds, and nothing more is sent', async () => {
    vi.useFakeTimers();
    const { plans, page, runs } = groupOn();
    plans.preview.push(async () => ok(plan, 201), async () => ok(plan, 201));
    plans.apply.push(async () => ok(planWith({ state: 'verified', own_save: { result: 'saved', version: 4 } }, 'complete', 4), 202));
    const first = runs.open('main', page)!;
    await runs.preview(first, request.settings);
    await runs.apply(first, plan);
    expect(runs.lines.main?.own?.saved).toBe(true);
    expect(first.scope.alive).toBe(false);
    // A sheet open on Sub when the group goes (the camera dropped from the catalog while the route stays open).
    const sheet = runs.open('sub', page)!;
    await runs.preview(sheet, request.settings);
    runs.end();
    expect(sheet.scope.alive).toBe(false);
    expect(page.alive).toBe(true);
    await runs.apply(sheet, plan);
    expect(plans.applies).toHaveLength(1);
    expect(runs.open('main', page)).toBeNull();
  });
});

describe('an overlapping apply retires the older review only once it has written', () => {
  /** Main applied `a.example`, verified, but not saved over a change elsewhere: Review Changes is offered. */
  async function refusedOnMain(group: ReturnType<typeof groupOn>) {
    await applied(group, 'main', [{ key: 'time_server', value: 'a.example' }]);
    expect(group.runs.lines.main?.own?.action?.label).toBe('Review Changes');
  }

  /** Sub previews `b.example` and applies it; its answer is held until `answer` is released. */
  async function heldOnSub(group: ReturnType<typeof groupOn>) {
    const asked = planFor('sub', [{ key: 'time_server', value: 'b.example' }], 'plan-sub');
    const answer = held<Result<Item_for_VideoPlan>>();
    group.plans.preview.push(async () => ok(asked, 201));
    group.plans.apply.push(() => answer.promise);
    const run = group.runs.open('sub', group.page)!;
    await group.runs.preview(run, asked.value.request.settings as Setting[]);
    const done = group.runs.apply(run, asked);
    return { asked, answer, done };
  }
  const finished = (asked: Item_for_VideoPlan, state: string) =>
    ok({ ...asked, version: 3, value: { ...asked.value, state: 'complete', outcomes: [{ ...asked.value.outcomes[0], state: state as PlanState }] } } as Item_for_VideoPlan, 202);

  it('while the newer apply is out, the older review waits and offers nothing', async () => {
    const group = groupOn();
    await refusedOnMain(group);
    const sub = await heldOnSub(group);
    expect(group.runs.lines.main?.own?.text).toMatch(/^Waiting for the other change to finish/);
    expect(group.runs.lines.main?.own?.action).toBeUndefined();
    group.runs.ownAction('main');
    expect(group.runs.reviewing).toBeNull();
    sub.answer.release(fail(410, 'expired'));
    await sub.done;
  });

  it('Not sent: the older review comes back as it was, and still opens its review', async () => {
    const group = groupOn();
    await refusedOnMain(group);
    const before = group.runs.lines.main?.own;
    const sub = await heldOnSub(group);
    sub.answer.release(fail(410, 'expired'));
    await sub.done;
    expect(group.runs.lines.sub?.outcome).toMatchObject({ kind: 'not-sent' });
    expect(group.runs.lines.main?.own).toEqual(before);
    group.runs.ownAction('main');
    expect(group.runs.reviewing?.rows.map((row) => row.yours)).toEqual(['a.example', 'a.example']);
  });

  it('Not sent, but the camera’s address moved meanwhile: the older review is retired for the address', async () => {
    const group = groupOn();
    await refusedOnMain(group);
    const sub = await heldOnSub(group);
    const item = group.cameras.item;
    group.runs.observe({ version: item.version + 1, value: { ...item.value, management: { url: 'http://127.0.0.1:9/onvif/device_service', driver: 'dahua' } } });
    sub.answer.release(fail(410, 'expired'));
    await sub.done;
    expect(group.runs.lines.main?.own?.text).toMatch(/address/);
    expect(group.runs.lines.main?.own?.action).toBeUndefined();
  });

  it('Not sent on the same stream: its line is shown, then the older review comes back under it', async () => {
    const group = groupOn();
    await refusedOnMain(group);
    const before = group.runs.lines.main?.own;
    const asked = planFor('main', [{ key: 'bitrate_bps', value: 2_000_000 }], 'plan-main-2');
    group.plans.preview.push(async () => ok(asked, 201));
    group.plans.apply.push(async () => fail(410, 'expired'));
    const run = group.runs.open('main', group.page)!;
    await group.runs.preview(run, asked.value.request.settings as Setting[]);
    await group.runs.apply(run, asked);
    expect(group.runs.lines.main?.outcome).toMatchObject({ kind: 'not-sent' });
    expect(group.runs.lines.main?.own).toEqual(before);
    expect(run.scope.alive).toBe(false);
    group.runs.ownAction('main');
    expect(group.runs.reviewing?.rows.map((row) => row.yours)).toEqual(['a.example', 'a.example']);
  });

  for (const [state, kind] of [['verified', 'applied'], ['restored', 'undone']] as const) {
    it(`${kind[0].toUpperCase()}${kind.slice(1)}: the older review is retired as replaced`, async () => {
      const group = groupOn();
      await refusedOnMain(group);
      const sub = await heldOnSub(group);
      sub.answer.release(finished(sub.asked, state));
      await sub.done;
      expect(group.runs.lines.sub?.outcome).toMatchObject({ kind });
      expect(group.runs.lines.main?.own?.text).toMatch(/later change to the camera replaced them/);
      expect(group.runs.lines.main?.own?.action).toBeUndefined();
    });
  }

  it('a Try Again read that ends while the newer apply is out waits too: no review opens, nothing is offered', async () => {
    const group = groupOn();
    // Main's save met a change elsewhere and its read failed: Try Again reads first.
    group.cameras.unreadable = true;
    await applied(group, 'main', [{ key: 'time_server', value: 'a.example' }]);
    expect(group.runs.lines.main?.own?.action?.label).toBe('Try Again');
    group.cameras.unreadable = false;
    // Its read is out when Sub's apply starts, and answers before Sub's does.
    const gate = held<void>();
    group.cameras.readGate = gate.promise;
    const reads = group.cameras.reads;
    group.runs.ownAction('main');
    await vi.waitFor(() => expect(group.cameras.reads).toBe(reads + 1));
    group.cameras.readGate = null;
    const sub = await heldOnSub(group);
    gate.release();
    await new Promise((done) => setTimeout(done, 0));
    expect(group.runs.reviewing).toBeNull();
    expect(group.runs.lines.main?.own?.text).toMatch(/^Waiting for the other change to finish/);
    // Sub's Not sent brings Main's Review Changes back.
    sub.answer.release(fail(410, 'expired'));
    await sub.done;
    expect(group.runs.lines.main?.own?.action?.label).toBe('Review Changes');
  });

  it('Not known: the older review is retired, saying the camera may have changed since', async () => {
    const group = groupOn();
    await refusedOnMain(group);
    const sub = await heldOnSub(group);
    sub.answer.release(finished(sub.asked, 'paused_by_camera'));
    await sub.done;
    expect(group.runs.lines.sub?.outcome).toMatchObject({ kind: 'not-known' });
    expect(group.runs.lines.main?.own?.text).toMatch(/camera may have changed since; check before saving/);
    expect(group.runs.lines.main?.own?.action).toBeUndefined();
    group.runs.ownAction('main');
    expect(group.runs.reviewing).toBeNull();
  });
});

describe('read-backs belong to the addresses they were read on', () => {
  const moved = (group: ReturnType<typeof groupOn>, change: (value: Camera) => Camera) => {
    const item = group.cameras.item;
    group.cameras.item = { version: item.version + 1, value: change(item.value) };
    group.runs.observe(group.cameras.item);
  };
  const stream = (value: Camera): Camera => ({ ...value, endpoints: { ...value.endpoints, main: 'rtsp://127.0.0.1:9/other' } });
  const management = (value: Camera): Camera => ({ ...value, management: { url: 'http://127.0.0.1:9/onvif/device_service', driver: 'dahua' } });

  /** A preview on `on` whose plan read the camera's values. */
  async function previewed(group: ReturnType<typeof groupOn>, on: 'main' | 'sub') {
    const asked = { ...plan, value: { ...plan.value, request: { ...plan.value.request, stream: on } } };
    group.plans.preview.push(async () => ok(asked, 201));
    const run = group.runs.open(on, group.page)!;
    await group.runs.preview(run, request.settings);
    expect(group.runs.readBack[on]?.size).toBeGreaterThan(0);
    return run;
  }

  it('a stream’s address change clears that stream’s read-back, and only that stream’s', async () => {
    const group = groupOn();
    await previewed(group, 'main');
    await previewed(group, 'sub');
    moved(group, stream);
    expect(group.runs.readBack.main).toBeUndefined();
    expect(group.runs.readBack.sub?.size).toBeGreaterThan(0);
  });

  it('a management address change clears both streams’ read-backs; a rename clears nothing', async () => {
    const group = groupOn();
    await previewed(group, 'main');
    await previewed(group, 'sub');
    moved(group, (value) => ({ ...value, name: 'Renamed' }));
    expect(group.runs.readBack.main?.size).toBeGreaterThan(0);
    moved(group, management);
    expect(group.runs.readBack.main).toBeUndefined();
    expect(group.runs.readBack.sub).toBeUndefined();
  });

  it('a preview answered after the address changed doesn’t put its values back', async () => {
    const group = groupOn();
    const answer = held<Result<Item_for_VideoPlan>>();
    group.plans.preview.push(() => answer.promise);
    const run = group.runs.open('main', group.page)!;
    const previewing = group.runs.preview(run, request.settings);
    moved(group, stream);
    answer.release(ok(plan, 201));
    expect((await previewing).kind).toBe('plan');
    expect(group.runs.readBack.main).toBeUndefined();
  });
});

describe('distinct values never read alike', () => {
  it('the plan sheet writes both out exactly when their words match: fps 10 beside 10.0000001', () => {
    const [fps] = planRows([{ requested: { key: 'fps', value: 10.0000001 }, current: { key: 'fps', value: 10 }, supported: true }]);
    expect(fps).toMatchObject({ now: '10 fps', wanted: '10.0000001 fps', same: false });
    expect(sideBySide('bitrate_bps', 1_024_000, 1_000_000)).toEqual(['1,024,000 bit/s', '1,000,000 bit/s']);
    // Different words stay in the plain ones.
    expect(sideBySide('bitrate_bps', 4_000_000, 2_000_000)).toEqual(['4 Mbit/s', '2 Mbit/s']);
  });

  it('the own-value review too: 1,024,000 beside 1,000,000', async () => {
    const group = groupOn();
    setElsewhere(group, [{ key: 'bitrate_bps', value: 1_024_000 }]);
    await applied(group, 'main', [{ key: 'bitrate_bps', value: 1_000_000 }, { key: 'bitrate_mode', value: 'cbr' }]);
    group.runs.ownAction('main');
    expect(group.runs.reviewing?.rows[0]).toMatchObject({ title: 'Bitrate limit', now: '1,024,000 bit/s', yours: '1,000,000 bit/s' });
  });
});

describe('the pause checks its lifetime first', () => {
  it('a lifetime ended as the apply is accepted: the run is stopped, with no polling read', async () => {
    const plans = new Plans();
    const life = new Lifetime();
    plans.apply.push(async () => ok(planWith({ state: 'applying' }, 'running', 2), 202));
    const result = await applyPlan(contextFor(life), plans, plan.id, { onAccepted: () => life.end() });
    expect(result).toEqual({ kind: 'stopped' });
    expect(plans.reads).toBe(0);
  });
});

describe('the server saves the applied values itself (video.save_own)', () => {
  const bitrate: Setting[] = [{ key: 'bitrate_bps', value: 2_000_000 }];

  it('saved: the line says the values are the camera’s own, the page sends no own-value write, and Change… doesn’t wait', async () => {
    const group = groupOn();
    const run = await applied(group, 'main', bitrate, { result: 'saved', version: 4 });
    expect(group.runs.lines.main?.outcome).toMatchObject({ kind: 'applied' });
    expect(group.runs.lines.main?.own).toEqual({ tone: 'info', text: 'Saved as this camera’s own camera video values too.', saved: true });
    expect(group.cameras.puts).toEqual([]);
    expect(group.runs.saving('main')).toBe(false);
    expect(run.scope.alive).toBe(false);
    expect(group.runs.open('main', group.page)).not.toBeNull();
  });

  it('address_changed: the address line, with nothing offered and nothing sent', async () => {
    const group = groupOn();
    await applied(group, 'main', bitrate, { result: 'address_changed' });
    const own = group.runs.lines.main?.own;
    expect(own?.text).toBe('Not saved as this camera’s own camera video values: the camera’s address changed after they were applied.');
    expect(own?.action).toBeUndefined();
    group.runs.ownAction('main');
    await Promise.resolve();
    expect(group.cameras.puts).toEqual([]);
  });

  it('changed_since: the camera is read, its line offers Review Changes from what is there now, and only the review’s confirmation saves', async () => {
    const group = groupOn();
    const time: Setting[] = [{ key: 'time_server', value: 'new.example' }];
    // Another device set Sub's time server meanwhile.
    const item = group.cameras.item;
    group.cameras.item = { version: item.version + 2, value: { ...item.value, settings: { ...item.value.settings, sub: [{ key: 'time_server', value: 'old.example' }] } } };
    const reads = group.cameras.reads;
    await applied(group, 'main', time, { result: 'changed_since', leaves: [{ stream: 'sub', key: 'time_server' }] });
    await vi.waitFor(() => expect(group.runs.lines.main?.own?.action?.kind).toBe('review'));
    expect(group.cameras.reads).toBe(reads + 1);
    expect(group.runs.lines.main?.own?.text).toMatch(/changed on another device meanwhile/);
    expect(group.runs.reviewing).toBeNull();
    expect(group.cameras.puts).toEqual([]);
    group.runs.ownAction('main');
    expect(group.runs.reviewing?.rows).toEqual([
      { stream: 'main', title: 'Time server', now: 'not set as its own', yours: 'new.example' },
      { stream: 'sub', title: 'Time server', now: 'old.example', yours: 'new.example' },
    ]);
    // The confirmation is the plan's own save on the server, against the version reviewed.
    group.plans.ownSave.push(async () => ok(withOwn(time, { result: 'saved', version: item.version + 3 }), 200));
    await group.runs.closeReview(true);
    expect(group.plans.ownSaves).toMatchObject([{ id: plan.id, cameraId: CAMERA, version: item.version + 2 }]);
    expect(group.cameras.puts).toEqual([]);
    expect(group.runs.lines.main?.own).toEqual({ tone: 'info', text: 'Saved as this camera’s own camera video values too.', saved: true });
  });

  it('changed_since when the camera can’t be read: no review to confirm, Try Again reads first', async () => {
    const group = groupOn();
    group.cameras.unreadable = true;
    await applied(group, 'main', bitrate, { result: 'changed_since', leaves: [{ stream: 'main', key: 'bitrate_bps' }] });
    await vi.waitFor(() => expect(group.runs.lines.main?.own?.text).toMatch(/couldn’t be read/));
    expect(group.runs.lines.main?.own?.action).toEqual({ label: 'Try Again', kind: 'try-again' });
    expect(group.runs.reviewing).toBeNull();
    expect(group.cameras.puts).toEqual([]);
    // The other editor's newer item is in the mirror already. Try Again reads the camera again and
    // opens the review; nothing is sent until the person confirms it.
    group.cameras.unreadable = false;
    const item = group.cameras.item;
    const newer = { version: item.version + 1, value: { ...item.value, settings: { ...item.value.settings, main: [{ key: 'bitrate_bps', value: 5_000_000 }] } } };
    group.cameras.item = newer;
    group.runs.observe(newer);
    const reads = group.cameras.reads;
    group.runs.ownAction('main');
    await vi.waitFor(() => expect(group.runs.reviewing).not.toBeNull());
    expect(group.cameras.reads).toBe(reads + 1);
    expect(group.runs.reviewing?.rows).toEqual([{ stream: 'main', title: 'Bitrate limit', now: '5 Mbit/s', yours: '2 Mbit/s' }]);
    expect(group.cameras.puts).toEqual([]);
    expect(group.plans.ownSaves).toEqual([]);
  });

  /** A finished plan of `settings` on main whose target verified with `own`. */
  function withOwn(settings: Setting[], own: VideoOutcome['own_save']): Item_for_VideoPlan {
    const asked = planFor('main', settings);
    return { ...asked, version: 5, value: { ...asked.value, state: 'complete', outcomes: [{ ...asked.value.outcomes[0], state: 'verified', own_save: own }] } };
  }

  /** A main-stream changed_since whose review is open, against an own bitrate limit of 5 Mbit/s set elsewhere. */
  async function reviewOpen(group: ReturnType<typeof groupOn>) {
    setElsewhere(group);
    await applied(group, 'main', bitrate, { result: 'changed_since', leaves: [{ stream: 'main', key: 'bitrate_bps' }] });
    await vi.waitFor(() => expect(group.runs.lines.main?.own?.action?.kind).toBe('review'));
    group.runs.ownAction('main');
    expect(group.runs.reviewing).not.toBeNull();
    return group.cameras.item.version;
  }

  it('a newer apply verified elsewhere meanwhile: superseded, said, nothing offered or written', async () => {
    const group = groupOn();
    await reviewOpen(group);
    group.plans.ownSave.push(async () => fail(409, 'superseded'));
    await group.runs.closeReview(true);
    expect(group.plans.ownSaves).toHaveLength(1);
    expect(group.runs.lines.main?.own).toEqual({ tone: 'slow', text: 'Not saved as this camera’s own camera video values: a later change to the camera replaced them.' });
    group.runs.ownAction('main');
    expect(group.runs.reviewing).toBeNull();
    expect(group.cameras.puts).toEqual([]);
    expect(group.plans.ownSaves).toHaveLength(1);
  });

  it('an address changed before the reviewed save: the address line, nothing offered', async () => {
    const group = groupOn();
    await reviewOpen(group);
    group.plans.ownSave.push(async () => fail(409, 'stale_plan'));
    await group.runs.closeReview(true);
    expect(group.runs.lines.main?.own).toEqual({ tone: 'slow', text: 'Not saved as this camera’s own camera video values: the camera’s address changed after they were applied.' });
    expect(group.cameras.puts).toEqual([]);
  });

  it('a 412 on the reviewed save: the camera is read again and the review opens on what is there now', async () => {
    const group = groupOn();
    const version = await reviewOpen(group);
    group.plans.ownSave.push(async () => fail(412, 'stale_version'));
    const item = group.cameras.item;
    group.cameras.item = { version: version + 1, value: { ...item.value, settings: { ...item.value.settings, main: [{ key: 'bitrate_bps', value: 6_000_000 }] } } };
    const reads = group.cameras.reads;
    await group.runs.closeReview(true);
    await vi.waitFor(() => expect(group.runs.reviewing?.rows).toEqual([{ stream: 'main', title: 'Bitrate limit', now: '6 Mbit/s', yours: '2 Mbit/s' }]));
    expect(group.cameras.reads).toBe(reads + 1);
    expect(group.plans.ownSaves).toHaveLength(1);
    group.plans.ownSave.push(async () => ok(withOwn(bitrate, { result: 'saved', version: version + 2 }), 200));
    await group.runs.closeReview(true);
    expect(group.plans.ownSaves.map((each) => each.version)).toEqual([version, version + 1]);
    expect(group.runs.lines.main?.own?.saved).toBe(true);
    expect(group.cameras.puts).toEqual([]);
  });

  it('nothing left to review (409 conflict): the plan is read and its line says what its save did', async () => {
    const group = groupOn();
    const version = await reviewOpen(group);
    group.plans.ownSave.push(async () => fail(409, 'conflict'));
    group.plans.read.push(async () => ok(withOwn(bitrate, { result: 'saved', version: version + 1 }), 200));
    await group.runs.closeReview(true);
    await vi.waitFor(() => expect(group.runs.lines.main?.own?.saved).toBe(true));
    expect(group.cameras.puts).toEqual([]);
  });

  it('not_saved: the reason in words, nothing offered and nothing sent', async () => {
    const cases: [VideoOutcome['own_save'], string][] = [
      [{ result: 'not_saved', code: 'not_found' }, 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the camera isn’t on the server any more.'],
      [{ result: 'not_saved', code: 'rate_limited' }, 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server was too busy to save them.'],
      [{ result: 'not_saved', code: 'invalid_value', reason: 'name_empty', field: 'name' }, 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server didn’t accept them. It needs a name.'],
      [{ result: 'not_saved', code: 'invalid_value', message: 'the stream address has a query the server doesn’t take' }, 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server didn’t accept them. The stream address has a query the server doesn’t take.'],
      [{ result: 'not_saved', code: 'invalid_value' }, 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server didn’t accept them.'],
    ];
    for (const [own, text] of cases) {
      const group = groupOn();
      await applied(group, 'main', bitrate, own);
      expect(group.runs.lines.main?.own).toEqual({ tone: 'bad', text });
      expect(group.cameras.puts).toEqual([]);
    }
  });

  it('not_saved without a reason: the check’s words or a plain line, never the field’s name', async () => {
    const lead = 'The camera has the new values, but they weren’t saved as this camera’s own camera video values: the server didn’t accept them';
    const cases: [VideoOutcome['own_save'], string][] = [
      [{ result: 'not_saved', code: 'invalid_value', field: 'settings', message: 'One of its own video or recording settings is not valid.' }, `${lead}. One of its own video or recording settings is not valid.`],
      [{ result: 'not_saved', code: 'invalid_value', field: 'settings' }, `${lead}.`],
      [{ result: 'not_saved', code: 'invalid_value', reason: 'a_reason_this_page_does_not_know', field: 'settings', message: 'one of its own settings is not valid' }, `${lead}. One of its own settings is not valid.`],
    ];
    for (const [own, text] of cases) {
      const group = groupOn();
      await applied(group, 'main', bitrate, own);
      expect(group.runs.lines.main?.own).toEqual({ tone: 'bad', text });
      expect(group.cameras.puts).toEqual([]);
    }
  });

  it('a verified outcome without a save: the line says the server didn’t say, and nothing is sent', async () => {
    const group = groupOn();
    await applied(group, 'main', bitrate, null);
    expect(group.runs.lines.main?.own).toEqual({ tone: 'bad', text: 'The camera has the new values, but the server didn’t say whether it saved them as this camera’s own camera video values.' });
    expect(group.cameras.puts).toEqual([]);
  });

  it('a changed_since review waits for a newer overlapping apply, and is retired once that one has written', async () => {
    const group = groupOn();
    setElsewhere(group);
    await applied(group, 'main', bitrate, { result: 'changed_since', leaves: [{ stream: 'main', key: 'bitrate_bps' }] });
    await vi.waitFor(() => expect(group.runs.lines.main?.own?.action?.kind).toBe('review'));
    await applied(group, 'main', [{ key: 'bitrate_bps', value: 3_000_000 }], { result: 'saved', version: 9 });
    expect(group.runs.lines.main?.own?.saved).toBe(true);
    group.runs.ownAction('main');
    expect(group.runs.reviewing).toBeNull();
    expect(group.cameras.puts).toEqual([]);
  });
});
