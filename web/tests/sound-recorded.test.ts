// Recorded sound: the words and the rules the web client and the apps share (`shared-fixtures/sound-recorded.json`), and how
// the web finds out where there is some.
import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';
import linkWordsShared from '../../shared-fixtures/clip-links.json';
import type { Camera, ClipLink, Grant, Range, SoundCoverage, SoundMode } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import type { Heard, SoundEnded } from '../src/lib/sw/hearing';
import { HeardCamera } from '../src/lib/sw/hearing';
import { CameraEar } from '../src/ui/camera-ear';
import { exportPath, exportQuery, savingText } from '../src/ui/camera-save';
import { hearingAllowed, NORMAL_SPEED, NOT_RECORDED, soundButton } from '../src/ui/camera-sound';
import { linkWords } from '../src/ui/clip-links';
import { DEVICE_DEFAULTS } from '../src/ui/device-settings';
import {
  addingLine, ADDING_SOUND, anySound, asksToDelete, BACKUP_SOUND_HELP, BACKUP_SOUND_TITLE, DELETE_SOUND, deleteSound, LINK_HAS_SOUND, NEAR_US, NO_SOUND_IN_CLIP, nothingToSave,
  RecordedSound, saveSound, SEND_SOUND_NOTE, sendSound, sendStarts, soundsOf, WITH_SOUND, WITHOUT_SOUND, type SoundHere,
} from '../src/ui/recorded-sound';
import { cameraPut } from '../src/ui/settings/camera-writes';
import { copiesSound } from '../src/ui/settings/event-backup';
import { panelRows } from '../src/ui/settings/sound-levels';
import { soundChoices, SOUND_HELP, SOUND_OFF_OFFERED, soundLabel, soundMode } from '../src/ui/settings/sound';

vi.mock('../src/lib/sw/sound-worklet.ts?worker&url', () => ({ default: '/assets/worklet.js' }));
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/sound-recorded.json', import.meta.url), 'utf8'));
const S = 1_000_000;
const DAY = 86_400 * S;
const answer = (ranges: Range[], truncated = false): Result<SoundCoverage> => ({ ok: true, value: { ranges, truncated }, headers: new Headers(), status: 200 });
const seconds = ([start, end]: number[], base = 0): Range => ({ start_us: base + start * S, end_us: base + end * S });
const settled = () => new Promise((done) => setTimeout(done));

describe('the words both clients share', () => {
  it('are the same', () => {
    expect([NOT_RECORDED, NORMAL_SPEED, WITH_SOUND, SEND_SOUND_NOTE]).toEqual(['notRecorded', 'normalSpeed', 'with', 'note'].map((name) => shared.words[name]));
    expect(DELETE_SOUND).toEqual({ question: shared.delete.question, text: shared.delete.text, confirm: shared.delete.confirm, keep: shared.delete.keep, ...shared.delete.row });
    expect([BACKUP_SOUND_TITLE, BACKUP_SOUND_HELP]).toEqual([shared.backup.title, shared.backup.help]);
    expect(NO_SOUND_IN_CLIP).toBe(shared.save.says);
    expect([ADDING_SOUND, LINK_HAS_SOUND]).toEqual([shared.adding.line, shared.link.says]);
    expect(soundChoices(true).map(({ value, label }) => ({ value, label, help: SOUND_HELP[value] }))).toEqual(shared.setting.choices);
    expect(soundChoices(false).map(({ value }) => value)).toEqual(['off', 'live']);
    expect(SOUND_OFF_OFFERED).toBe(shared.setting.helpOffOffered);
    expect(shared.setting.read.map(([stored]: [string | null]) => soundMode(stored))).toEqual(shared.setting.read.map(([, mode]: [unknown, string]) => mode));
    expect(soundLabel('recorded')).toBe('Live and recorded');
  });
});

describe('the speaker over a recording', () => {
  const ok = { main: { sound: { state: 'ok', offered: 'AAC' } }, sub: {} } as never;
  type Row = { name: string; capability: boolean; recordedCapability: boolean; allowed: boolean; setting: string; live: boolean; rate: number; hasSound: boolean | null; on: boolean;
    expect: { shown: boolean; on: boolean; why: string | null } };
  it.each(shared.button as Row[])('$name', (c) => {
    // No sound here is the same whether there is some elsewhere or none at all.
    for (const here of c.hasSound === null ? [null] : c.hasSound ? ['here'] : ['elsewhere', 'none']) {
      const got = soundButton({
        capability: c.capability, recorded: c.recordedCapability, sound: c.setting, allowed: c.allowed, live: c.live,
        normal: c.rate === 1, here: here as SoundHere, on: c.on, streams: ok, profile: 'main', decoder: true, safari: false,
      });
      expect(got).toEqual(c.expect.shown ? { on: c.expect.on, why: c.expect.why } : null);
    }
  });

  it.each(shared.buttonElse.cases as Record<string, unknown>[])('$who', (given) => {
    const c = { ...shared.buttonElse.usual, ...given };
    const sound = c.microphone === null ? undefined : { state: c.microphone, offered: 'AAC' };
    const got = soundButton({
      capability: true, recorded: true, sound: c.setting, allowed: true, live: false, here: c.here as SoundHere, on: c.chosen,
      streams: { main: { sound }, sub: {} } as never, profile: 'main', decoder: true, safari: false,
    });
    expect(got).toEqual(c.button);
  });

  it('says so where this browser can’t play it, unless there is none to play', () => {
    const over = (here: SoundHere) => soundButton({
      capability: true, recorded: true, sound: 'recorded', allowed: true, live: false, here, on: true,
      streams: { main: { sound: { state: 'ok', offered: 'AAC' } }, sub: {} } as never, profile: 'main', decoder: false, safari: true,
    });
    expect(over('here')).toEqual({ on: false, why: 'Update Safari to hear sound' });
    expect(over('elsewhere')).toEqual({ on: false, why: NOT_RECORDED });
  });

  it('is for who may hear a recording, live and recorded each by its own right', () => {
    for (const { role, grant, live, recorded } of shared.hearing.cases) {
      const person = { role, grants: grant ? [{ camera_id: 'a', ...grant } as Grant] : [] };
      expect([hearingAllowed(person, 'a', true, 'live'), hearingAllowed(person, 'a', true, 'playback')], JSON.stringify(grant)).toEqual([live, recorded]);
    }
  });

  it('opens this device’s volume alone', () => {
    const rows = (live: boolean) => panelRows({ ownVolume: true, admin: true, capability: true, live, levels: { microphone: 100, noise_reduction: 0, speaker: 100 } });
    expect([rows(true), rows(false)]).toEqual([shared.panel.live, shared.panel.recorded]);
  });
});

describe('where there is recorded sound', () => {
  it('is told of a moment by what was answered', async () => {
    expect(NEAR_US).toBe(shared.here.nearS * S);
    for (const { known, ranges, at, is } of shared.here.cases) {
      // Asked when the server's now was 10 s past what is known: the newest may still be on its way.
      const sounds = new RecordedSound(async () => answer(ranges.map((range: number[]) => seconds(range, DAY))), () => DAY + ((known?.[1] ?? 1_000) + 10) * S);
      if (known) sounds.want(seconds(known, DAY));
      await settled();
      expect(sounds.at(DAY + at * S), JSON.stringify({ ranges, at })).toBe(is);
    }
  });

  it('is asked for once a day looked at, and only today again, after a minute', async () => {
    let nowUs = 10 * DAY + 3_600 * S, nowMs = 0;
    const ask = vi.fn(async (range: Range) => answer(range.start_us >= 10 * DAY ? [seconds([0, 100], 10 * DAY)] : []));
    const sounds = new RecordedSound(ask, () => nowUs, () => nowMs);
    const look = async (us: number) => { sounds.want({ start_us: us, end_us: us + 1 }); await settled(); };
    await look(8 * DAY + 5 * S);
    for (let second = 0; second < 50; second++) await look(8 * DAY + second * S);
    expect(ask.mock.calls).toEqual([[{ start_us: 8 * DAY, end_us: 9 * DAY }]]);
    await look(nowUs);
    await look(nowUs);
    expect(ask).toHaveBeenCalledTimes(2);
    nowMs += 60_000;
    nowUs += 60 * S;
    await look(nowUs);
    // From where it left off.
    expect(ask.mock.lastCall).toEqual([{ start_us: nowUs - 70 * S, end_us: nowUs }]);
    expect(sounds.at(10 * DAY + 50 * S)).toBe('here');
    expect([sounds.within(seconds([90, 200], 10 * DAY)), sounds.within(seconds([100, 200], 10 * DAY)), sounds.within(seconds([0, 10], 9 * DAY))]).toEqual([true, false, null]);
  });

  it('is asked for on from where a long answer was cut, and again after no answer', async () => {
    const answers: Result<SoundCoverage>[] = [{ ok: false, kind: 'network', message: '' }, answer([seconds([0, 10])], true), answer([seconds([20, 30])])];
    let nowMs = 0;
    const ask = vi.fn(async (_: Range) => answers.shift()!);
    const sounds = new RecordedSound(ask, () => 5 * DAY, () => nowMs);
    sounds.want(seconds([0, 1]));
    await settled();
    expect(sounds.at(5 * S)).toBeNull();
    nowMs = 60_000;
    sounds.want(seconds([0, 1]));
    await settled();
    expect(ask.mock.calls.map(([range]) => range.start_us)).toEqual([0, 0, 10 * S]);
    expect([sounds.at(5 * S), sounds.at(25 * S), sounds.at(50 * S)]).toEqual(['here', 'here', 'elsewhere']);
  });

  it('of a camera is looked for from the newest on, a week at a time, and forgotten once it is deleted', async () => {
    const soundCoverage = vi.fn(async (_id: string, { start_us, stream }: Range & { stream: string }) => answer(start_us < 10 * DAY && stream === 'sub' ? [seconds([0, 1])] : []));
    const client = { soundCoverage, deleteSound: vi.fn(async () => ({ ok: true, value: undefined, headers: new Headers(), status: 202 }) as const) };
    expect(await anySound(client, 'a', { main: 14 * DAY, sub: 2 * DAY }, 20 * DAY)).toBe(true);
    expect(soundCoverage.mock.calls.map(([, { stream, start_us, end_us }]) => [stream, start_us / DAY, end_us / DAY])).toEqual([['main', 14, 20], ['sub', 13, 20], ['sub', 6, 13]]);
    expect(await anySound(client, 'a', { main: null, sub: null }, 20 * DAY)).toBe(false);
    const session = { client, serverNowUs: () => 20 * DAY };
    const sounds = soundsOf(session, 'a', 'sub');
    expect(soundsOf(session, 'a', 'sub')).toBe(sounds);
    sounds.want(seconds([0, 1]));
    await settled();
    expect(sounds.at(0)).toBe('here');
    const key = '0190b6a2-0000-7000-8000-000000000001';
    await deleteSound(client, 'a', key);
    expect(client.deleteSound.mock.calls).toEqual([['a', key]]);
    expect(sounds.at(0)).toBeNull();
  });
});

describe('the choice', () => {
  const view = () => ({ listen: vi.fn() }) satisfies Heard;
  it('goes with the picture on the screen, live or recorded, and only one of them is heard', () => {
    let heard: Heard | null = null, ended: (why: SoundEnded) => void = () => {};
    const sound = { port: () => ({}) as MessagePort, baseUs: 0, fault: () => {} };
    const ear = new CameraEar({
      start: async (what, over) => { heard = what; ended = over; what.listen(sound); },
      stop: (what) => { heard = null; what.listen(null); },
    });
    let on = false;
    ear.on.subscribe((value) => { on = value; });
    const live = view(), recorded = view(), next = view();
    ear.from(live);
    expect([on, live.listen.mock.calls]).toEqual([false, []]);
    ear.turn(true);
    expect(heard).toBeInstanceOf(HeardCamera);
    ear.from(recorded);
    expect([live.listen.mock.calls, recorded.listen.mock.calls]).toEqual([[[sound], [null]], [[sound]]]);
    // The next event's camera is on the screen before the last one's has gone.
    ear.from(next);
    ear.leave(recorded);
    expect([on, next.listen.mock.calls]).toEqual([true, [[sound]]]);
    ear.from(null);
    expect([on, next.listen.mock.lastCall]).toEqual([true, [null]]);
    const why = vi.fn();
    ear.turn(false);
    ear.turn(true, why);
    ended('interrupted');
    expect([on, why.mock.calls]).toEqual([false, [['interrupted']]]);
  });
});

describe('settings', () => {
  it('ask whether to delete what was recorded, and say so where a camera is added', () => {
    for (const { from, to, some, asks } of shared.delete.asks) expect(asksToDelete(from, to, some), `${from} ${to}`).toBe(asks);
    for (const { recorded, microphone, shown } of shared.adding.cases) expect(addingLine(recorded, microphone)).toBe(shown ? shared.adding.line : null);
    for (const [sound, on] of shared.backup.read) expect(copiesSound({ cameras: [], classes: [], left_objects: false, motion: false, ...(sound !== null && { sound }) })).toBe(on);
  });

  it('send the third choice to the server', () => {
    const camera = { name: 'A', enabled: true, endpoints: {}, settings: {} } as unknown as Camera;
    const sent = (sound: SoundMode | 'something new') => cameraPut({ ...camera, sound } as Camera).sound;
    expect([sent('recorded'), sent('live'), sent('off'), sent('something new')]).toEqual(['recorded', 'live', 'off', undefined]);
  });
});

describe('a clip with sound', () => {
  it('is saved by the choice on the device, where somebody may hear it', () => {
    expect(DEVICE_DEFAULTS.saveSound).toBe(shared.save.default);
    for (const { recorded, allowed, known, some, chosen, shown, asks } of shared.save.cases) {
      expect(saveSound({ may: recorded && allowed, known, some, chosen })).toEqual({ shown, asks });
    }
    for (const { setting, allowed, known, some, says } of shared.save.saysCases) expect(nothingToSave({ setting, may: allowed, known, some })).toBe(says ? shared.save.says : null);
    const ability = { skipGaps: true, limits: {} as never };
    const range = seconds([0, 10]);
    expect(exportPath('a', exportQuery(range, ability, true))).toMatch(/&gaps=skip&sound=1$/);
    expect(exportPath('a', exportQuery(range, ability))).not.toMatch(/sound/);
    const said = savingText('A', range, [], DAY, 'UTC');
    for (const [header, end] of shared.save.answer.cases) expect(savingText('A', range, [], DAY, 'UTC', header)).toBe(said + end);
    expect(WITHOUT_SOUND).toBe(' · without sound');
  });

  it('is sent only when that was chosen for a clip that has some', () => {
    for (const { setting, on } of shared.send.starts) expect(sendStarts(setting), setting).toBe(on);
    expect(sendStarts(undefined)).toBe(false);
    for (const { recorded, allowed, someInAny, someInChosen, on, shown, works, sends } of shared.send.cases) {
      expect(sendSound({ may: recorded && allowed, someInAny, someInChosen, on })).toEqual({ shown, works, sends: sends === true });
    }
  });

  it('has a link that says so', () => {
    const { usual } = linkWordsShared.links, now = linkWordsShared.now_us;
    for (const { link, line } of shared.link.cases) {
      const { stops, ...rest } = { ...usual, ...link };
      expect(linkWords({ ...rest, stops_at_us: now + stops * S } as unknown as ClipLink, now, 'UTC')).toBe(line);
    }
  });
});
