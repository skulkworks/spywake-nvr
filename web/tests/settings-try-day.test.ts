// Trying a change on a day that has been: the words for each case, and that an answer to an older outline never replaces a newer one's.
import { describe, expect, it } from 'vitest';
import type { NewTrial, Trial, TrialCheck } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { answerWords, askVideo, barWords, checkNotes, checkWords, dayName, dayNotes, daysOf, DayTrials, effectWords, onBar, rulesWords, tabsOf, yesterdayOf, zoneNote, type TrialServer, type Tried, type TryState } from '../src/ui/settings/try-day';

const HOUR = 3_600_000_000;
const START = Date.UTC(2026, 11, 26) * 1000;
const trial = (over: Partial<Trial> = {}): Trial => ({
  id: 't', day: '2026-12-26', start_us: START, end_us: START + 24 * HOUR, oldest_day: '2026-12-20', camera_ids: ['cam'], counted: 'events',
  before: 67, after: 12, stays: 10, goes: 57, new: 2, unsure: 0, also: null, rules: [], dots: [], unknown: [], changed: null, uncovered: false, stays_unsure: false, check: null, ...over,
} as Trial);
const NOTES = { timeZone: 'UTC', yesterday: '2026-12-26', camera: (id: string) => (id === 'cam' ? 'Driveway' : 'Garage') };
const said = (tried: Tried, t: Trial) => { const a = answerWords(tried, t, 'Yesterday'); return `${a.lead ? `${a.lead} ` : ''}${a.number ? `${a.number} ` : ''}${a.text}`; };

describe('what a zone or a rule would have done', () => {
  it('counts with the count as saved, and says when nothing changes', () => {
    expect(said('zone', trial())).toBe('12 events in this zone, 67 as saved');
    expect(zoneNote(trial())).toBe('The 57 stay in Events. They’re just not in this zone. To stop something being noticed at all, add a mask.');
    expect(said('zone', trial({ before: null, after: 1, stays: 0, goes: 0, new: 1 }))).toBe('1 event in this zone');
    expect(said('rule', trial({ counted: 'alerts', before: 41, after: 9 }))).toBe('9 alerts, 41 as saved');
    expect(said('rule', trial({ before: 41, after: 41, stays: 41, goes: 0, new: 0 }))).toBe('Nothing changes: the same 41 alerts.');
    // The same number, but not the same events.
    expect(said('zone', trial({ before: 2, after: 2, stays: 0, goes: 2, new: 2 }))).toBe('2 events in this zone, 2 as saved');
    expect(tabsOf('zone', trial()).map((tab) => `${tab.label} ${tab.count}`)).toEqual(['No longer 57', 'New 2', 'Still in 10']);
    expect(rulesWords(trial({ rules: [{ id: 'r', name: 'Someone on the drive', before: 41, after: 9 }, { id: 's', name: 'Cars', before: 3, after: 3 }] })))
      .toEqual(['The rule “Someone on the drive” would have sent 9 alerts in place of 41.', 'The rule “Cars” would have sent the same 3 alerts.']);
  });

  it('says what goes under a mask for certain, and what might', () => {
    const also = { counted: 'motion', before: 1712, goes: 40, unsure: 12, new: 0 } as const;
    const street = trial({ before: 81, after: 23, goes: 58, new: 0, stays: 5, unsure: 18, also });
    expect(said('mask', street)).toBe('At least 58 of 81 events go');
    expect(effectWords('mask', street)).toEqual(['18 more might go. What was kept of the day can’t tell.', 'Of the 1,712 events with only motion, 40 go and 12 more might.']);
    expect(tabsOf('mask', street).map((tab) => `${tab.label} ${tab.count}`)).toEqual(['No longer 58', 'Might go 18', 'Same 5']);
    expect(said('mask', trial({ before: 81, goes: 1, new: 0, stays: 80 }))).toBe('1 of 81 events goes');
    const some = trial({ before: 81, goes: 0, new: 0, stays: 79, unsure: 2, uncovered: true });
    expect(said('mask', some)).toBe('None of the 81 events is sure to go.');
    expect(effectWords('mask', some)).toEqual(['2 might go. What was kept of the day can’t tell.',
      'Part of what the saved mask covers is open with this one. What would have been found there can only be told from the day’s video.']);
    const motion = trial({ counted: 'motion', before: 80, goes: 30, new: 0, stays: 50, also: { counted: 'events', before: 81, goes: 0, unsure: 3, new: 0 } });
    expect(said('mask', motion)).toBe('30 of 80 events with only motion go');
    expect(effectWords('mask', motion)).toEqual(['Of the 81 events with a person, vehicle or animal, 3 might go too, because the server looks more often where something moves.']);
    expect(said('mask', trial({ before: 81, goes: 0, new: 0, stays: 81 }))).toBe('Nothing changes: the same 81 events.');
    // Made smaller: nothing goes, but there may be more than before.
    expect(said('mask', trial({ before: 81, goes: 0, new: 0, stays: 81, uncovered: true }))).toBe('The 81 events stay.');
    expect(said('mask', trial({ before: 0, goes: 0, new: 0, stays: 0, uncovered: true }))).toBe('No events as saved.');
  });

  it('counts at a higher confidence', () => {
    const higher = trial({ before: 81, after: 73, goes: 8, new: 0, stays: 70, unsure: 3 });
    expect(said('confidence', higher)).toBe('73 events, 81 as saved');
    expect(effectWords('confidence', higher)).toEqual(['3 of them might go too. What was kept of the day can’t tell.', 'What goes may still be listed as motion.']);
    expect(dayNotes('confidence', trial({ changed: { at_us: START + 14 * HOUR, made: false } }), NOTES))
      .toEqual(['This confidence was changed at 14:00. “As saved” counts the whole day with the confidence as it is now.']);
  });

  it('gives no number where nothing is known', () => {
    const off = trial({ unknown: [{ camera_id: 'cam', start_us: START, end_us: START + 24 * HOUR, reason: 'detection_off' }] });
    expect(said('zone', off)).toBe('This can’t be tried on yesterday: nothing was looked at that day.');
    expect(said('zone', trial({ oldest_day: '2026-12-27' }))).toBe('Nothing is kept from yesterday.');
    expect(said('zone', trial({ oldest_day: null }))).toBe('Nothing is kept from yesterday.');
  });

  it('says when nothing was looked at, and since when what is saved has been so', () => {
    const night = { camera_id: 'cam', start_us: START + 2 * HOUR + HOUR / 6, end_us: START + 2.5 * HOUR + HOUR / 6, reason: 'detection_off' } as const;
    expect(dayNotes('zone', trial({ unknown: [night], changed: { at_us: START + 14 * HOUR + HOUR / 12, made: false } }), NOTES)).toEqual([
      'Detection was off from 02:10 to 02:40, so nothing is known about that time.',
      'This zone was changed at 14:05. “As saved” counts the whole day with the zone as it is now.',
    ]);
    expect(dayNotes('zone', trial({ changed: { at_us: START + 33 * HOUR, made: true } }), NOTES))
      .toEqual(['This zone was made at 09:00 today. “As saved” counts the whole day as if it had been there.']);
    // Several cameras: the server is off for all of them at once, detection for one by name.
    const away = (camera: string) => ({ camera_id: camera, start_us: START + 23 * HOUR, end_us: START + 24 * HOUR, reason: 'server_off' as const });
    expect(dayNotes('rule', trial({ camera_ids: ['cam', 'b'], unknown: [away('cam'), away('b'), { ...night, camera_id: 'b' }] }), NOTES)).toEqual([
      'The server wasn’t running from 23:00 to midnight, so nothing is known about that time.',
      'Detection was off on Garage from 02:10 to 02:40, so nothing is known about that time.',
    ]);
  });

  it('offers the days there are events of', () => {
    expect(yesterdayOf(START + 25 * HOUR, 'UTC')).toBe('2026-12-26');
    expect(yesterdayOf(START + 25 * HOUR, 'America/Boise')).toBe('2026-12-25');
    expect(daysOf('2026-12-26', '2026-12-24', '2026-12-26')).toEqual(['2026-12-26', '2026-12-25', '2026-12-24']);
    expect(daysOf('2026-12-26', null, '2026-12-26')).toEqual(['2026-12-26']);
    expect(['2026-12-26', '2026-12-24', '2026-11-30'].map((day) => dayName(day, '2026-12-26'))).toEqual(['Yesterday', 'Thu 24 Dec', 'Mon 30 Nov']);
  });
});

const MIN = 60_000_000;
const check = (over: Partial<TrialCheck> = {}): TrialCheck => ({
  state: 'running', whole_day: true, kept: [{ start_us: START, end_us: START + 24 * HOUR }], looked: [{ start_us: START, end_us: START + 6 * HOUR }],
  kept_us: 24 * HOUR, total_us: 24 * HOUR, done_us: 6 * HOUR, unread_us: 0, left_s: 1500, no_video: 0, not_found: 0, no_close_up: false, ...over,
} as TrialCheck);

describe('a look at the day’s video', () => {
  it('says how far it is and why it waits, and gives no more than what it has seen', () => {
    const lower = trial({ before: 20, after: 21, stays: 20, goes: 0, new: 1, check: check() });
    expect(said('confidence', lower)).toBe('So far 21 events, 20 as saved');
    const none = (done_us: number) => said('confidence', trial({ before: 0, after: 0, stays: 0, goes: 0, new: 0, check: check({ done_us } as Partial<TrialCheck>) }));
    expect([none(0), none(MIN)]).toEqual(['Nothing is checked yet.', 'No events so far.']);
    expect(checkWords(lower, 'Yesterday')).toBe('Checking yesterday’s video: 6 hours of 24 hours. About 25 minutes left.');
    const at = (over: Partial<TrialCheck>, day = 'Yesterday') => checkWords(trial({ check: check({ total_us: 37 * MIN, done_us: 14 * MIN, ...over } as Partial<TrialCheck>) }), day);
    expect(at({ state: 'waiting' })).toBe('Waiting: the cameras need the detector. 14 of 37 minutes done.');
    expect(at({ state: 'paused' })).toBe('Paused at 14 of 37 minutes. The check ends if it stays paused for 10 minutes.');
    expect(at({ state: 'stopped' })).toContain('ended at 14 of 37 minutes, because it was paused for 10 minutes');
    expect(at({ state: 'running', left_s: 40 } as Partial<TrialCheck>)).toBe('Checking yesterday’s video: 14 of 37 minutes. Less than a minute left.');
    expect(at({ state: 'queued' }, 'Sat 26')).toBe('Another check is before this one. The video of Sat 26 is next.');
    expect(at({ state: 'failed' })).toContain('stopped at 14 of 37 minutes');
    expect(onBar({ start_us: START + 6 * HOUR, end_us: START + 12 * HOUR } as never, lower)).toEqual({ left: 25, width: 25 });
  });

  it('says what couldn’t be looked at, and that it isn’t what the cameras saw live', () => {
    const over = (more: Partial<TrialCheck>) => trial({ before: 81, after: 83, stays: 81, goes: 0, new: 2, check: check({ state: 'finished', ...more }) });
    const some = over({ kept_us: 37 * MIN, total_us: 37 * MIN, done_us: 37 * MIN, unread_us: 2 * MIN, no_close_up: true } as Partial<TrialCheck>);
    expect(said('confidence', some)).toBe('83 events in the video that was kept, 81 as saved');
    expect(checkWords(some, 'Yesterday')).toBe('Checked 35 minutes of video. The rest of yesterday has none, so what would have been found there can’t be known.');
    expect(barWords(some)).toBe('There is video of 37 minutes of the day. 35 of 37 minutes checked.');
    expect(checkNotes(some)).toEqual(['2 minutes of the video couldn’t be read, so nothing is known about that time.',
      'Both counts come from looking at the video again. That is not quite what the cameras saw live, so “as saved” can differ a little from Events.',
      'This camera also takes close-up looks, and the check doesn’t, so it can miss small things far away.']);
    const all = over({ done_us: 24 * HOUR } as Partial<TrialCheck>);
    expect(said('confidence', all)).toBe('83 events, 81 as saved');
    expect(checkWords(all, 'Yesterday')).toBe('Checked all of yesterday’s video.');
    // Detection was off all day: the video answers all the same.
    expect(said('model', { ...all, unknown: [{ camera_id: 'cam', start_us: START, end_us: START + 24 * HOUR, reason: 'detection_off' }] } as Trial)).toBe('83 events, 81 as saved');
    expect(tabsOf('mask', all).map((tab) => tab.label)).toEqual(['No longer', 'New', 'Same']);
  });

  it('counts as checked only what was read', () => {
    const over = (more: object, counts: Partial<Trial> = {}) => trial({ before: 0, after: 0, stays: 0, goes: 0, new: 0, ...counts, check: check({ state: 'finished', done_us: 24 * HOUR, ...more } as Partial<TrialCheck>) });
    const most = over({ unread_us: 2 * HOUR }, { before: 9, after: 9, stays: 9 });
    expect(checkWords(most, 'Yesterday')).toBe('Checked 22 hours of yesterday’s video.');
    expect(barWords(most)).toBe('There is video of the whole day. 22 hours of 24 hours checked.');
    expect(said('model', most)).toBe('Nothing changes: the same 9 events in the video that could be read.');
    expect(checkNotes(most)[0]).toBe('2 hours of the video couldn’t be read, so nothing is known about that time.');
    const none = over({ unread_us: 24 * HOUR });
    expect(checkWords(none, 'Yesterday')).toBe('None of yesterday’s video could be read.');
    expect(said('model', none)).toBe('Nothing could be checked.');
    const little = over({ whole_day: false, total_us: MIN, done_us: MIN, unread_us: MIN / 2 });
    expect(checkWords(little, 'Yesterday')).toBe('Checked less than a minute of video around the events.');
  });

  it('is offered for what stays under a mask as well, which its tracks can’t tell for certain', () => {
    const stays = trial({ before: 81, after: 81, goes: 0, new: 0, stays: 81, stays_unsure: true });
    expect(said('mask', stays)).toBe('None of the 81 events is sure to go.');
    expect(effectWords('mask', stays)).toEqual(['A mask hides movement too, so some that stay here might still go. Only their video can tell.']);
    expect(askVideo('mask', { kind: 'answer', trial: stays })).toBe('Check Their Video');
    expect(said('mask', { ...stays, goes: 3, stays: 78 })).toBe('At least 3 of 81 events go');
    // One that ended early can be asked for again.
    const ended = (state: TrialCheck['state']) => askVideo('mask', { kind: 'answer', trial: { ...stays, check: check({ state }) } });
    expect([ended('stopped'), ended('failed'), ended('paused'), ended('finished')]).toEqual(['Check Again', 'Check Again', null, null]);
  });

  it('is offered for what might go, and says why some of it stays open', () => {
    const might = trial({ before: 81, after: 78, goes: 3, new: 0, stays: 75, unsure: 3 });
    expect(askVideo('confidence', { kind: 'answer', trial: might })).toBe('Check Their Video');
    expect(askVideo('mask', { kind: 'answer', trial: trial({ unsure: 0, uncovered: true }) })).toBe('Check the Video');
    expect(askVideo('confidence', { kind: 'video' })).toBe('Check the Video');
    expect(askVideo('zone', { kind: 'answer', trial: trial() })).toBeNull();
    const checked = { ...might, unsure: 2, check: check({ whole_day: false, state: 'finished', total_us: 4 * MIN, done_us: 4 * MIN, no_video: 1, not_found: 1 } as Partial<TrialCheck>) };
    expect(askVideo('confidence', { kind: 'answer', trial: checked })).toBeNull();
    expect(checkWords(checked, 'Yesterday')).toBe('Checked 4 minutes of video around the events.');
    expect(checkNotes(checked)).toEqual(['1 event of those that might go has no video, so that stays open.',
      '1 event of those that might go wasn’t found in the video as saved either, so that stays open.']);
    expect(effectWords('confidence', checked)).toEqual(['What goes may still be listed as motion.']);
  });
});

describe('asking', () => {
  const zoneAt = (x: number) => ({ zone: { id: null, value: { camera_id: 'cam', name: '', polygon: [{ x, y: 0 }], classes: [] } } });
  function asker() {
    const sent: { body: NewTrial; answer: (result: Result<Trial>) => Promise<void> }[] = [];
    const states: TryState[] = [];
    const forgotten: string[] = [];
    const server: TrialServer & { now: Trial | null } = {
      now: null,
      start: (body) => new Promise((resolve) => {
        sent.push({ body, answer: async (result) => { resolve(result); await new Promise((done) => setTimeout(done)); } });
      }),
      read: async () => (server.now ? { ok: true, value: server.now, headers: new Headers(), status: 200 } : { ok: false, kind: 'api', status: 410, error: { code: 'expired' } } as Result<Trial>),
      pause: async () => ({ ok: true, value: trial(), headers: new Headers(), status: 200 }),
      forget: async (id) => { forgotten.push(id); },
    };
    const trials = new DayTrials(server, (state) => states.push(state), 1);
    const ok = (id: string): Result<Trial> => ({ ok: true, value: trial({ id }), headers: new Headers(), status: 200 });
    return { trials, sent, states, ok, server, forgotten, x: (n: number) => sent[n].body.change.zone!.value.polygon[0].x };
  }

  const lower = { confidence: { camera_id: 'cam', min_confidence: 0.25 } };
  const needsVideo = { ok: false, kind: 'api', status: 422, error: { code: 'invalid_value', reason: 'needs_video' } } as Result<Trial>;
  const looks = (over: Partial<TrialCheck> = {}): Result<Trial> => ({ ok: true, value: trial({ id: 'look', check: check(over) }), headers: new Headers(), status: 200 });
  const settled = () => new Promise((done) => setTimeout(done, 20));

  it('a lower confidence is looked for in the video only when that is asked for, and followed to its end', async () => {
    const { trials, sent, states, server } = asker();
    trials.ask('2026-12-26', lower);
    await sent[0].answer(needsVideo);
    expect(states.at(-1)).toEqual({ kind: 'video' });
    expect(sent.map((each) => each.body.video)).toEqual([false]);
    trials.look();
    server.now = trial({ id: 'look', after: 3, check: check({ state: 'finished' }) });
    await sent[1].answer(looks());
    expect(sent[1].body).toEqual({ day: '2026-12-26', change: lower, video: true });
    await settled();
    expect(states.at(-1)).toMatchObject({ kind: 'answer', trial: { after: 3, check: { state: 'finished' } } });
  });

  it('another change ends the look at the video; closing the sheet leaves it going', async () => {
    const { trials, sent, states, server, forgotten } = asker();
    trials.ask('2026-12-26', lower);
    await sent[0].answer(needsVideo);
    trials.look();
    server.now = trial({ id: 'look', check: check() });
    await sent[1].answer(looks());
    trials.stop();
    expect(forgotten).toEqual([]);
    trials.ask('2026-12-26', lower);
    await sent[2].answer(needsVideo);
    trials.look();
    await sent[3].answer(looks());
    trials.ask('2026-12-26', { confidence: { camera_id: 'cam', min_confidence: 0.3 } });
    expect(forgotten).toEqual(['look']);
    await sent[4].answer(needsVideo);
    trials.look();
    server.now = null;
    await sent[5].answer(looks());
    await settled();
    expect(states.at(-1)).toEqual({ kind: 'failed', text: 'The server was restarted, and the check ended with it.', again: true });
  });

  it('an answer for an older outline never replaces a newer one’s, and only the newest waits', async () => {
    const { trials, sent, states, ok, x } = asker();
    trials.ask('2026-12-26', zoneAt(0.1));
    trials.ask('2026-12-26', zoneAt(0.2));
    trials.ask('2026-12-26', zoneAt(0.3));
    expect(sent).toHaveLength(1);
    await sent[0].answer(ok('first'));
    // The first answer was to an outline since moved: it isn't shown, and the one between was never asked.
    expect(states.some((state) => state.kind === 'answer')).toBe(false);
    expect(sent).toHaveLength(2);
    expect(x(1)).toBe(0.3);
    await sent[1].answer(ok('third'));
    expect(states.at(-1)).toMatchObject({ kind: 'answer', trial: { id: 'third' } });
    // The same again asks nothing; a changed saved version does.
    trials.ask('2026-12-26', zoneAt(0.3));
    expect(sent).toHaveLength(2);
    trials.ask('2026-12-26', zoneAt(0.3), 5);
    expect(sent).toHaveLength(3);
    expect(states.at(-1)).toMatchObject({ kind: 'asking', before: { id: 'third' } });
  });

  it('hidden, an answer still out is ignored; a failure can be asked again', async () => {
    const { trials, sent, states, ok } = asker();
    trials.ask('2026-12-26', zoneAt(0.1));
    trials.stop();
    await sent[0].answer(ok('late'));
    expect(states.at(-1)).toEqual({ kind: 'off' });
    trials.ask('2026-12-26', zoneAt(0.1));
    await sent[1].answer({ ok: false, kind: 'network', message: '' });
    expect(states.at(-1)).toEqual({ kind: 'failed', text: 'Can’t reach the server.', again: true });
    trials.again();
    await sent[2].answer(ok('again'));
    expect(states.at(-1)).toMatchObject({ kind: 'answer', trial: { id: 'again' } });
  });
});
