// Talking through a camera: who gets the button, what the bar says when, and one bar from its opening to its end. The words and
// cases are the apps' too (talk.json).
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { SpeakerHealth, TalkReply, Talking } from '../src/lib/sw/api';
import type { MicrophoneEar } from '../src/lib/sw/talk-microphone';
import { rightsWords, setRight, type Rights } from '../src/ui/settings/people';
import * as speaker from '../src/ui/settings/speaker';
import * as talk from '../src/ui/talk';

type Step = [what: string, phase: talk.TalkPhase, microphone: boolean, note: string | null, sent: string | null];
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/talk.json', import.meta.url), 'utf8')) as {
  words: Record<string, string>;
  times: Record<'longestS' | 'shortMs' | 'soundBackMs', number>;
  button: { cases: { who: string; capability: boolean; talk: boolean | null; role: 'admin' | 'viewer'; grant: { live: boolean; playback: boolean; talk?: boolean } | null; known: boolean; live: boolean; alone: boolean; shown: boolean }[] };
  bar: { cases: { when: string; open: boolean; phase: talk.TalkPhase; seconds?: number; heard: boolean; else?: string; note?: string; mic: string; hold: string | null; look: string | null; time: string | null; under: string | null; pill: string | null }[] };
  refused: Record<string, string>; ended: Record<string, string | null>; here: Record<string, string>;
  runs: { cases: { name: string; steps: Step[] }[] };
  settings: {
    title: string; choices: unknown; help: Record<string, string>; check: string; checking: string; notReached: string; checkFailed: string;
    who: Record<string, string>; last: Record<string, string>; now: string; lasted: { duration_us: number | null; words: string }[];
    cases: { when: string; speaker: SpeakerHealth | null; live: boolean; asked: boolean; row: 'choice' | 'words' | null; line: string | null }[];
  };
  people: { words: { rights: Rights; words: string }[] };
};
const reasons = (words: Record<string, string | null>) => Object.entries(words).filter(([reason]) => reason !== 'about');
const CAMERA = '0198c0de-0000-7000-8000-000000000001', OTHER = '0198c0de-0000-7000-8000-000000000002';

describe('the microphone button', () => {
  it.each(shared.button.cases)('$who: $shown', ({ capability, talk: has, role, grant, known, live, alone, shown }) => {
    const grants = [{ camera_id: OTHER, live: true, playback: true, talk: true }, ...(grant ? [{ camera_id: CAMERA, ...grant }] : [])];
    expect(talk.talkOffered({ capability, talk: has, live, alone, allowed: talk.talkingAllowed({ role, grants }, CAMERA, known) })).toBe(shown);
  });
});

describe('what is said', () => {
  it.each(shared.bar.cases)('$when', ({ open, phase, seconds, heard, note, mic, hold, look, time, under, pill, else: other = null }) => {
    const denied = note === 'denied';
    const words = !note ? null : { why: note, words: denied ? under! : talk.endedWords(note) && note in shared.ended ? talk.endedWords(note)! : talk.hereWords(note as 'short') };
    expect(talk.talkView({ open, phase, seconds, other, note: words, heard })).toEqual({ mic, pill, bar: open ? { hold, look, time, under } : null });
  });

  it('gives every reason its words, and one from a newer server those of the nearest', () => {
    for (const [reason, words] of reasons(shared.refused)) expect(talk.refusedWords(reason, 'Sam')).toBe(words!.replace('{name}', 'Sam'));
    for (const [reason, words] of reasons(shared.ended)) expect(talk.endedWords(reason)).toBe(words);
    for (const [reason, words] of reasons(shared.here)) expect(talk.hereWords(reason as 'left')).toBe(words);
    expect(talk.refusedWords('toString')).toBe(shared.refused.unavailable);
    expect(talk.endedWords('later')).toBe(shared.ended.camera);
    const { button, hold, spokenHint, soundMuted, gone } = shared.words;
    expect([talk.TALK, talk.HOLD, talk.SPOKEN_HINT, talk.SOUND_MUTED, talk.TALK_GONE]).toEqual([button, hold, spokenHint, soundMuted, gone]);
    expect([talk.SHORT_MS, talk.SOUND_BACK_MS]).toEqual([shared.times.shortMs, shared.times.soundBackMs]);
  });

  it('says how to allow the microphone in the browser at hand', () => {
    const browsers = ['Chrome on Mac', 'Firefox on Windows', 'Safari on Mac', 'Safari on iPhone'].map((name) => talk.allowWords(name));
    expect(new Set(browsers).size).toBe(4);
  });
});

/** A bar on a clock, a socket and a microphone of the test's own. */
function bar() {
  const sent: (string | ArrayBuffer)[] = [], timers: { at: number; run: () => void }[] = [];
  let ms = 0, ear: MicrophoneEar | null = null, state!: talk.TalkState, wires = 0;
  let on: { message(reply: TalkReply): void; closed(): void };
  const made = new talk.TalkBar({
    wire: (given) => { on = given; wires++; return { send: (message) => { sent.push(message); }, behind: () => false, close: () => {} }; },
    microphone: (given) => { ear = given; return { stop: () => { ear = null; } }; },
    now: () => ms,
    after: (wait, run) => {
      const timer = { at: ms + wait, run };
      timers.push(timer);
      return () => { if (timers.includes(timer)) timers.splice(timers.indexOf(timer), 1); };
    },
    changed: (next) => { state = next; }, loud: () => {}, allow: () => 'how',
  });
  made.open();
  let number = 0;
  const to = (at: number) => {
    for (;;) {
      const next = timers.filter((timer) => timer.at <= at).sort((a, b) => a.at - b.at)[0];
      if (!next) break;
      timers.splice(timers.indexOf(next), 1);
      ms = next.at;
      next.run();
    }
    ms = at;
  };
  const says = (reply: Record<string, unknown>) => on.message({ talk: number, ...reply } as unknown as TalkReply);
  const ready = () => says({ type: 'ready', rate: 16_000, block_samples: 320, longest_us: 60_000_000 });
  let blocks = 0;
  const block = () => ear?.block({ atUs: blocks++ * 20_000, samples: new Int16Array(320), loud: 0.5 });
  return {
    made, to, says, ready, block, press: (how: 'hold' | 'press' = 'hold') => { number++; made.press(how); },
    lose: () => on.closed(), get state() { return state; }, get listens() { return ear !== null; }, get wires() { return wires; }, get ear() { return ear; },
    /** The commands sent since last asked, and how many blocks. */
    take: () => {
      const all = sent.splice(0);
      const commands = all.filter((each) => typeof each === 'string').map((each) => { const { type, talk } = JSON.parse(each) as { type: string; talk: number }; return `${type} ${talk}`; });
      return { commands, blocks: all.filter((each): each is ArrayBuffer => typeof each !== 'string') };
    },
  };
}

describe('one bar', () => {
  it.each(shared.runs.cases)('$name', ({ steps }) => {
    const it = bar();
    for (const [what, phase, microphone, note, sent] of steps) {
      const [verb, detail, name] = what.replace('let go', 'release').split(' ');
      if (verb === 'press' || verb === 'release') it.to(Number(detail) * 1_000);
      if (verb === 'press') it.press();
      else if (verb === 'release') it.made.letGo();
      else if (verb === 'ready') { it.block(); it.ready(); }
      else if (verb === 'refused') it.says({ type: 'refused', reason: detail, name });
      else if (verb === 'ended') it.says({ type: 'ended', reason: detail });
      else if (verb === 'left') it.made.left();
      else if (verb === 'lost') it.lose();
      else if (verb === 'shut') it.made.shut();
      expect([what, it.state.phase, it.listens, it.state.note?.why ?? null, it.take().commands.at(-1) ?? null]).toEqual([what, phase, microphone, note, sent]);
    }
  });

  it('sends the voice only once the camera listens, and nothing after it was let go', () => {
    const it = bar();
    it.press();
    it.block();
    expect(it.take().blocks).toHaveLength(0);
    it.ready();
    it.block();
    it.block();
    const { blocks } = it.take();
    expect(blocks.map((each) => each.byteLength)).toEqual([648, 648]);
    const [first, second] = blocks.map((each) => new DataView(each).getBigInt64(0));
    expect(second - first).toBe(20_000n);
    const late = it.ear!;
    it.to(1_000);
    it.made.letGo();
    late.block({ atUs: 60_000, samples: new Int16Array(320), loud: 1 });
    expect(it.take()).toEqual({ commands: ['stop 1'], blocks: [] });
  });

  it('keeps the talk with silence while a slow microphone opens, says Talking only then, and gives up on one that never does', () => {
    const it = bar();
    it.press();
    it.ready();
    it.to(2_000);
    expect(it.state.phase).toBe('connecting');
    expect(it.take().blocks.length).toBeGreaterThan(3);
    it.block();
    expect(it.state.phase).toBe('talking');
    it.take();
    it.to(3_000);
    expect(it.take().blocks).toHaveLength(0);
    it.made.letGo();
    it.press();
    it.ready();
    it.to(9_000);
    expect([it.state.phase, it.state.note?.why, it.listens]).toEqual(['idle', 'microphone', false]);
  });

  it('ends after a minute by itself, also when the server says nothing', () => {
    const it = bar();
    it.press();
    it.block();
    it.ready();
    it.to(59_999);
    expect(it.state.phase).toBe('talking');
    it.to(60_000);
    expect([it.state.phase, it.state.note?.why, it.listens]).toEqual(['idle', 'longest', false]);
  });

  it('opens a new connection for the press after one was lost, and never talks by itself', () => {
    const it = bar();
    it.lose();
    it.to(60_000);
    expect(it.wires).toBe(1);
    it.press();
    expect([it.wires, it.state.phase]).toEqual([2, 'connecting']);
  });

  it('shuts the microphone when no answer ever comes, however it was begun, and the next press gets another connection', () => {
    for (const how of ['press', 'hold'] as const) {
      const it = bar();
      it.press(how);
      it.block();
      it.to(14_999);
      expect([it.state.phase, it.listens]).toEqual(['connecting', true]);
      it.to(15_000);
      expect([it.state.phase, it.state.note?.why, it.listens]).toEqual(['idle', 'lost', false]);
      it.press();
      expect(it.wires).toBe(2);
      // Answered, it isn't cut off.
      it.block();
      it.ready();
      it.to(40_000);
      expect(it.state.phase).toBe('talking');
    }
  });

  it('is never begun by the click a finger or the mouse leaves behind, however late it comes', () => {
    expect([0, 1, 2].map((detail) => talk.unheldClick({ detail }))).toEqual([true, false, false]);
    const button = readFileSync(new URL('../src/ui/CameraTalk.svelte', import.meta.url), 'utf8');
    expect(button.match(/onclick=.*/g)).toEqual(['onclick={(event) => { if (unheldClick(event)) toggle(); }}']);
  });

  it('says nothing of a tap by keyboard or screen reader, which nobody holds', () => {
    const it = bar();
    it.press('press');
    it.to(100);
    it.made.letGo();
    expect(it.state.note).toBeNull();
  });

  it('knows its own talk in the mirror from somebody else’s', () => {
    const it = bar(), entry = (since_us: number, name: string): Talking => ({ camera_id: CAMERA, name, since_us });
    expect(it.made.other(entry(1, 'Sam'))).toBe('Sam');
    expect(it.made.other(null)).toBeNull();
    it.press();
    expect(it.made.other(entry(2, 'Kim'))).toBeNull();
    it.block();
    it.ready();
    it.to(2_000);
    it.made.letGo();
    // Its end reaches the mirror a moment later, and Sam may begin at once.
    expect(it.made.other(entry(2, 'Kim'))).toBeNull();
    expect(it.made.other(entry(3, 'Sam'))).toBe('Sam');
    // Refused, there is none of its own.
    it.made.other(null);
    it.press();
    expect(it.made.other(entry(4, 'Sam'))).toBeNull();
    it.says({ type: 'refused', reason: 'busy', name: 'Sam' });
    expect(it.made.other(entry(4, 'Sam'))).toBe('Sam');
  });
});

describe('Settings', () => {
  it.each(shared.settings.cases)('the Speaker row: $when', ({ speaker: health, live, asked, row, line }) => {
    expect(speaker.speakerRow({ speaker: health, live, asked })).toEqual(row && { kind: row, line: line?.replace('{offered}', health!.offered!.join(', ')) ?? null });
  });

  it('has the apps’ words', () => {
    const { choices, help, check, checking, notReached, checkFailed, who, last, now, lasted } = shared.settings;
    expect(speaker.SPEAKER_CHOICES).toEqual(choices);
    expect(speaker.SPEAKER_HELP).toEqual(help);
    expect([speaker.CHECK_AGAIN, speaker.SPEAKER_CHECKING, speaker.SPEAKER_NOT_REACHED, speaker.SPEAKER_CHECK_FAILED, speaker.TALKING_NOW]).toEqual([check, checking, notReached, checkFailed, now]);
    expect({ ...speaker.WHO_TALKS, nobody: 'Admins only' }).toEqual(who);
    expect(speaker.LAST_TALKED).toEqual(last);
    for (const { duration_us, words } of lasted) expect(speaker.lasted(duration_us)).toBe(words);
  });

  it('allows talking with Live alone, and says so in a person’s rights', () => {
    for (const { rights, words } of shared.people.words) expect(rightsWords(rights)).toBe(words);
    const user = { name: 'Sam', role: 'viewer' as const, grants: [{ camera_id: CAMERA, live: true, playback: true }] };
    const allowed = setRight(user, CAMERA, 'talk', true);
    expect(allowed.grants).toEqual([{ camera_id: CAMERA, live: true, playback: true, talk: true }]);
    expect(setRight(allowed, CAMERA, 'live', false).grants).toEqual([{ camera_id: CAMERA, live: false, playback: true }]);
  });
});
