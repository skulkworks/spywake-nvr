// Turning off the clock and the name cameras write into their own video, on many cameras from one sheet.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Health, Item_for_VideoPlan, PlanState, PutPlanVideo, VideoOutcome } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { doneRow, offWords, readRow, seenInVideo, TextOff, type OffRow } from '../src/ui/settings/camera-text-off';
import { Lifetime } from '../src/ui/settings/engine';
import type { PlanClient } from '../src/ui/settings/video-plan-run';

type Switch = { supported: boolean; on: boolean | null };
const field = (key: 'osd_clock' | 'osd_title', { supported, on }: Switch) =>
  ({ requested: { key, value: false }, current: on === null ? null : { key, value: on }, supported });
const outcome = (state: PlanState, clock?: Switch, title: Switch = { supported: true, on: false }, warnings: string[] = []) => ({
  camera_id: 'x', state, warnings, fields: [],
  channels: clock ? [{ channel: 1, streams: ['main', 'sub'], state, fields: [field('osd_clock', clock), field('osd_title', title)] }] : [],
}) as unknown as VideoOutcome;
const ON = { supported: true, on: true }, OFF = { supported: true, on: false }, UNKNOWN = { supported: false, on: null };

/** A server whose cameras answer a reading with `reads`, and a change with `ends`. */
function server(reads: Record<string, VideoOutcome>, ends: Record<string, PlanState> = {}) {
  const asked: string[] = [];
  const plan = (id: string, value: VideoOutcome, state: string): Result<Item_for_VideoPlan> =>
    ({ ok: true, status: 200, headers: new Headers(), value: { id, version: 1, value: { state, outcomes: [value] } } as unknown as Item_for_VideoPlan });
  const client = {
    planVideo: async (body: PutPlanVideo) => { const id = body.targets[0].camera_id; asked.push(`read ${id}`); return plan(id, reads[id], 'pending'); },
    applyVideoPlan: async (id: string) => {
      asked.push(`change ${id}`);
      if (!ends[id]) return { ok: false, kind: 'api', status: 409, code: 'stale_plan', error: { code: 'stale_plan', message: '' } };
      return plan(id, { ...reads[id], channels: reads[id].channels!.map((each) => ({ ...each, state: ends[id] })) }, 'complete');
    },
  } as unknown as PlanClient;
  const life = new Lifetime();
  let rows: ReadonlyMap<string, OffRow> = new Map();
  const run = new TextOff({ connected: () => true, lifetime: () => life }, client, () => 1, (next) => { rows = next; });
  return { asked, life, run, kinds: () => Object.fromEntries([...rows].map(([id, { kind }]) => [id, kind])) };
}
afterEach(() => { vi.useRealTimers(); });

describe('turning off the text cameras add to their video', () => {
  const reads = {
    drive: outcome('ready', ON, ON), gate: outcome('ready', ON), yard: outcome('unsupported', undefined, undefined, ['unsupported_camera']),
    porch: outcome('verified', OFF), barn: outcome('failed', undefined, undefined, ['camera_unavailable']), side: outcome('ready', ON, UNKNOWN),
  };
  const all = Object.keys(reads);

  it('reads every camera and changes nothing until it is told to, also when it is closed first', async () => {
    const { run, asked, kinds, life } = server(reads, { drive: 'verified' });
    await run.read(all);
    expect(kinds()).toEqual({ drive: 'on', gate: 'on', yard: 'manual', porch: 'off', barn: 'unread', side: 'on' });
    expect(asked).toEqual(all.map((id) => `read ${id}`));
    life.end();
    await run.apply(all);
    expect(asked.filter((each) => each.startsWith('change'))).toEqual([]);
  });

  it('changes only the chosen ones that add some, in turn, and one that fails doesn’t stop the rest', async () => {
    const { run, asked, kinds } = server(reads, { drive: 'restored', side: 'verified' });
    await run.read(all);
    asked.length = 0;
    await run.apply(['drive', 'gate', 'yard', 'porch', 'side']);
    // Gate's settings changed after it was read, so the server refuses its plan.
    expect(asked).toEqual(['change drive', 'change gate', 'change side']);
    expect(kinds()).toEqual({ drive: 'failed', gate: 'failed', yard: 'manual', porch: 'off', barn: 'unread', side: 'done' });
  });

  it('reads a camera again when its turn comes long after it was read', async () => {
    vi.useFakeTimers();
    const { run, asked } = server(reads, { drive: 'verified' });
    await run.read(['drive']);
    vi.advanceTimersByTime(5 * 60_000);
    await run.apply(['drive']);
    expect(asked).toEqual(['read drive', 'read drive', 'change drive']);
  });

  it('says what each camera adds and how it ended, never calling an unsure one turned off', () => {
    expect(offWords(readRow(reads.drive))).toBe('Adds its clock and name.');
    expect(offWords(readRow(reads.side))).toBe('Adds its clock. If it adds its name too, that can only be turned off in the camera’s own settings.');
    expect(offWords(readRow(reads.porch))).toBe('Already off.');
    expect(offWords(readRow(reads.yard))).toMatch(/^Can’t be changed from here/);
    expect(offWords(readRow(reads.barn))).toBe('The camera didn’t answer.');
    expect(offWords(doneRow(outcome('verified', ON), null))).toBe('Turned off.');
    expect(offWords(doneRow({ ...outcome('verified', ON), own_save: { result: 'not_saved' } } as unknown as VideoOutcome, null))).toBe('Turned off. The server couldn’t save that with the camera’s settings.');
    for (const state of ['restored', 'stale', 'failed', 'rollback_failed', 'applying'] as const) expect(doneRow(outcome(state, ON), null).kind, state).toBe('failed');
    expect(doneRow(undefined, null).kind).toBe('failed');
  });

  it('knows from the server’s own look which cameras add some, and says nothing while that is being checked', () => {
    const health = (kinds: string[], warnings: string[] = []) => ({ streams: { main: { osd_rects: kinds.map((kind) => ({ kind })), warnings }, sub: null } }) as unknown as Health;
    expect([['clock', 'title'], ['title'], []].map((kinds) => seenInVideo(health(kinds)))).toEqual(['clock and name', 'name', null]);
    expect(seenInVideo(health(['clock'], ['osd_refresh_pending']))).toBeNull();
    expect(seenInVideo(undefined)).toBeNull();
    // Turned off here: what was known before says nothing any more, and the server's next word does.
    const before = health(['clock']);
    expect([seenInVideo(before, before), seenInVideo(health(['title']), before)]).toEqual([null, 'name']);
  });
});
