// Trying a change on a day that has been, before it is saved (docs/api.md, POST /trials): what is asked and when, and the words of the answer. A number is only shown with what it was counted from; where the answer isn't known, that is said and there is no number. Plain TypeScript, for the zones and masks editor, the rule sheet, the confidence sheet and their tests.
import { modeUnknownWords } from '../house-mode';
import type { IncidentItem, NewTrial, Trial, TrialChange, TrialCheck, TrialEvent, TrialSpan, TrialVerdict } from '../../lib/sw/api';
import type { Control, Result } from '../../lib/sw/control';
import { addCalendarDays, diffCalendarDays, formatTime, formatWeekdayDate, localDateKey, localDateOf, type LocalDate } from '../timeline/timezone';
import { capital } from '../words';
import { REASONS } from './lines';

export const TRIALS_CAPABILITY = 'analysis.trials.v1';

/** What is being tried: it decides the words. */
export type Tried = 'zone' | 'rule' | 'mask' | 'confidence' | 'model';

export type TryState =
  /** Not asked, or hidden. */
  | { readonly kind: 'off' }
  /** Asked; `before` is the answer shown until the new one comes. */
  | { readonly kind: 'asking'; readonly before: Trial | null }
  | { readonly kind: 'answer'; readonly trial: Trial }
  /** Only the day's video can answer it, and nobody has asked for that yet. */
  | { readonly kind: 'video' }
  | { readonly kind: 'failed'; readonly text: string; /** Asking the same again may work. */ readonly again: boolean };

const BUSY = 'The server is busy. Try again in a moment.';

/** What is asked of the server. */
export interface TrialServer {
  start(body: NewTrial, signal: AbortSignal): Promise<Result<Trial>>;
  read(id: string, signal: AbortSignal): Promise<Result<Trial>>;
  pause(id: string, paused: boolean): Promise<Result<Trial>>;
  forget(id: string): Promise<unknown>;
}

export const trialServer = (client: Control): TrialServer => ({
  start: (body, signal) => client.startTrial(body, signal),
  read: (id, signal) => client.trial(id, signal),
  pause: (id, paused) => client.pauseTrial(id, paused),
  forget: (id) => client.forgetTrial(id),
});

/** An event of a day tried to be opened: a stored one, or one that only a look at the video found, with its picture. */
export interface Opened {
  readonly item: IncidentItem;
  readonly picture: string | null;
}

/** What opening `event` shows; null when it is no longer kept. */
export function openedOf(event: TrialEvent, picture: string | null): Opened | null {
  if (event.incident) return { item: event.incident, picture: null };
  if (!event.picture) return null;
  const { at_us, end_us, camera_id, classes } = event;
  return {
    picture,
    item: { id: event.picture, camera_id, classes, kind: classes.length ? 'object' : 'motion', start_us: at_us, end_us, activity_start_us: at_us, activity_end_us: end_us, track_ids: [], zone_ids: [] },
  };
}

const OVER: ReadonlySet<TrialCheck['state']> = new Set(['finished', 'failed', 'stopped']);
/** Whether a trial's look at the day's video still goes on. */
export const looking = (trial: Trial | null | undefined): boolean => !!trial?.check && !OVER.has(trial.check.state);

const nap = (ms: number, signal: AbortSignal) => new Promise<void>((done) => {
  const timer = setTimeout(done, ms);
  signal.addEventListener('abort', () => { clearTimeout(timer); done(); }, { once: true });
});

/**
 * Asks for one thing's trials, one at a time: while one is out only the newest change waits, so a point moved with the arrow keys never piles requests up, and the answer to an older change is dropped when a newer one waits. The same change isn't asked twice.
 *
 * `look` has the day's video looked at for the change asked last, and follows it. Another change cancels that look: nobody waits for its answer any more. Hiding doesn't: it can take an hour, and asked for again with the same change it is found where it is.
 */
export class DayTrials {
  private state: TryState = { kind: 'off' };
  private wanted: { readonly key: string; readonly body: NewTrial } | null = null;
  private asked: string | null = null;
  private out: AbortController | null = null;
  /** Following a look at the video. */
  private follow: AbortController | null = null;

  constructor(
    private readonly server: TrialServer,
    private readonly changed: (state: TryState) => void,
    private readonly every = 1000,
  ) {}

  /** Asks what `change` does to `day`; `basis` is what is saved now, so that a change of it asks again. */
  ask(day: string, change: TrialChange, basis: unknown = null): void {
    const body = { day, change, video: false };
    const key = JSON.stringify([body, basis]);
    if (key === this.asked) return;
    this.leave(true);
    this.want(key, body, this.shown);
  }

  /** Asks again after a failure. */
  again(): void {
    if (this.asked === null || this.state.kind !== 'failed') return;
    this.leave(false);
    this.want(this.asked, this.bodyOf(this.asked), null);
  }

  /** Has the day's video looked at for what was asked last. */
  look(): void {
    if (this.asked === null || looking(this.shown)) return;
    this.want(this.asked, { ...this.bodyOf(this.asked), video: true }, this.shown);
  }

  /** Pauses the look at the video, or lets it go on. */
  async pause(paused: boolean): Promise<void> {
    const trial = this.shown;
    if (!looking(trial) || !trial) return;
    const result = await this.server.pause(trial.id, paused);
    if (result.ok && this.shown?.id === trial.id && this.state.kind === 'answer') this.set({ kind: 'answer', trial: result.value });
  }

  /** Ends the look at the video: back to what the tracks alone say. */
  cancel(): void {
    if (this.asked === null || !this.shown?.check) return;
    this.leave(true);
    this.want(this.asked, this.bodyOf(this.asked), null);
  }

  /** Hidden, or its sheet closed: nothing more is asked and an answer still out is ignored. A look at the video goes on. */
  stop(): void {
    this.wanted = null;
    this.asked = null;
    this.out?.abort();
    this.out = null;
    this.leave(false);
    this.set({ kind: 'off' });
  }

  private get shown(): Trial | null {
    return this.state.kind === 'answer' ? this.state.trial : this.state.kind === 'asking' ? this.state.before : null;
  }

  private bodyOf(key: string): NewTrial {
    return (JSON.parse(key) as [NewTrial])[0];
  }

  /** Stops following the look at the video, and with `forget` ends it on the server. */
  private leave(forget: boolean) {
    const trial = this.shown;
    this.follow?.abort();
    this.follow = null;
    if (forget && trial && looking(trial)) void this.server.forget(trial.id);
  }

  private want(key: string, body: NewTrial, before: Trial | null) {
    this.asked = key;
    this.wanted = { key, body };
    this.set({ kind: 'asking', before });
    if (!this.out) void this.run();
  }

  private set(state: TryState) {
    this.state = state;
    this.changed(state);
  }

  private async run() {
    const out = new AbortController();
    this.out = out;
    while (this.wanted) {
      const { body } = this.wanted;
      this.wanted = null;
      const result = await this.server.start(body, out.signal);
      if (this.out !== out) return;
      // Something newer waits: this answer is to an older change.
      if (this.wanted) {
        if (result.ok && looking(result.value)) void this.server.forget(result.value.id);
        continue;
      }
      if (result.ok) {
        this.set({ kind: 'answer', trial: result.value });
        if (looking(result.value)) void this.watch(result.value.id);
      } else if (result.kind === 'api' && result.error.reason === 'needs_video') this.set({ kind: 'video' });
      else this.set({ kind: 'failed', ...failure(result) });
    }
    this.out = null;
  }

  /** Reads the look at the video until it is over. */
  private async watch(id: string) {
    const follow = new AbortController();
    this.follow = follow;
    while (this.follow === follow) {
      await nap(this.every, follow.signal);
      if (this.follow !== follow) return;
      const result = await this.server.read(id, follow.signal);
      if (this.follow !== follow) return;
      if (result.ok) {
        this.set({ kind: 'answer', trial: result.value });
        if (!looking(result.value)) this.follow = null;
      } else if (result.kind === 'api' && result.status === 410) {
        this.follow = null;
        this.set({ kind: 'failed', text: 'The server was restarted, and the check ended with it.', again: true });
      }
      // Anything else is the network's: asked again.
    }
  }
}

function failure(result: Exclude<Result<Trial>, { ok: true }>): { text: string; again: boolean } {
  if (result.kind === 'network') return { text: 'Can’t reach the server.', again: true };
  if (result.kind === 'api') {
    const reason = result.error.reason;
    if (reason === 'no_video') return { text: 'This can’t be tried on that day: no video was kept of it.', again: false };
    if (reason === 'no_model') return { text: 'This can’t be tried: there is no detector model.', again: false };
    if (reason && Object.hasOwn(REASONS, reason)) return { text: REASONS[reason], again: false };
    if (result.status === 409 || result.status === 429 || result.status === 503) return { text: BUSY, again: true };
  }
  return { text: 'This couldn’t be worked out.', again: true };
}

// --- Days -------------------------------------------------------------------------------------------------------

/** Most days offered: more than any day's events are looked back at. */
const MAX_DAYS = 60;

const parseDay = (day: string): LocalDate => {
  const [year, month, date] = day.split('-').map(Number);
  return { year, month, day: date };
};
/** Noon of a day as if the zone were UTC: only its weekday and date are read from it. */
const noonUs = (date: LocalDate) => Date.UTC(date.year, date.month - 1, date.day, 12) * 1000;
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

export const yesterdayOf = (nowUs: number, timeZone: string): string => localDateKey(addCalendarDays(localDateOf(nowUs, timeZone), -1));

/** "Yesterday", or "Sat 26 Dec". */
export function dayName(day: string, yesterday: string): string {
  if (day === yesterday) return 'Yesterday';
  const date = parseDay(day);
  return `${formatWeekdayDate(noonUs(date), 'UTC')} ${MONTHS[date.month - 1]}`;
}

/** The days there are events of, newest first: yesterday back to the oldest, and always the one chosen. */
export function daysOf(yesterday: string, oldest: string | null | undefined, chosen: string): string[] {
  const from = parseDay(yesterday);
  const count = oldest ? Math.min(MAX_DAYS, Math.max(1, diffCalendarDays(from, parseDay(oldest)) + 1)) : 1;
  const days = Array.from({ length: count }, (_, back) => localDateKey(addCalendarDays(from, -back)));
  return days.includes(chosen) ? days : [...days, chosen].sort().reverse();
}

// --- Words ------------------------------------------------------------------------------------------------------

const number = (n: number) => n.toLocaleString('en-GB');
const plural = (n: number, one: string, many = `${one}s`) => `${number(n)} ${n === 1 ? one : many}`;

/** The answer's line: a number written large with the words around it, or words alone. */
export type Answer = { readonly lead?: string; readonly number?: string; readonly text: string };

/** Whether anything is known of the day: not when it wasn't looked at from beginning to end. */
export function dayKnown(trial: Trial): boolean {
  return !trial.camera_ids.length || !trial.camera_ids.every((camera) => {
    let at = trial.start_us as number;
    for (const gap of trial.unknown.filter((each) => each.camera_id === camera)) if (gap.start_us <= at) at = Math.max(at, gap.end_us);
    return at >= trial.end_us;
  });
}

/** The count, in the plan's words. `day` is `dayName`'s. */
export function answerWords(tried: Tried, trial: Trial, day: string): Answer {
  if (trial.check?.whole_day) return lookedWords(trial);
  const on = day === 'Yesterday' ? 'yesterday' : `on ${day}`;
  if (!dayKnown(trial)) return { text: `This can’t be tried ${on === 'yesterday' ? 'on yesterday' : on}: nothing was looked at that day.` };
  if (!trial.oldest_day || trial.oldest_day > trial.day) return { text: `Nothing is kept from ${on === 'yesterday' ? 'yesterday' : day}.` };
  const { before, after } = trial;
  if (tried === 'mask') return maskWords(trial);
  const things = (n: number) => (tried === 'rule' ? (n === 1 ? 'alert' : 'alerts') : n === 1 ? 'event' : 'events');
  const where = tried === 'zone' ? ' in this zone' : '';
  if (before !== null && before !== undefined && !trial.goes && !trial.new && !trial.unsure) {
    return { text: before ? `Nothing changes: the same ${number(before)} ${things(before)}${where}.` : `Nothing changes: no ${things(0)}${where} either way.` };
  }
  return { number: number(after), text: `${things(after)}${where}${before === null || before === undefined ? '' : `, ${number(before)} as saved`}` };
}

/** The count of a day whose video was looked at from beginning to end, or as far as that has come. */
function lookedWords(trial: Trial): Answer {
  const check = trial.check!;
  const before = trial.before ?? 0;
  const motion = trial.counted === 'motion' ? ' with only motion' : '';
  const read = readOf(check);
  const some = kept(trial) === 'some' ? ' in the video that was kept' : missed(check) ? ' in the video that could be read' : '';
  const things = (n: number) => `${n === 1 ? 'event' : 'events'}${motion}`;
  if (looking(trial)) {
    if (!trial.after && !before) return { text: read ? 'No events so far.' : 'Nothing is checked yet.' };
    return { lead: 'So far', number: number(trial.after), text: `${things(trial.after)}, ${number(before)} as saved` };
  }
  if (!read) return { text: 'Nothing could be checked.' };
  if (check.state === 'finished' && !trial.goes && !trial.new) return { text: before ? `Nothing changes: the same ${number(before)} ${things(before)}${some}.` : `Nothing changes: no ${things(0)}${some} either way.` };
  return { number: number(trial.after), text: `${things(trial.after)}${check.state === 'finished' ? some : ' until it stopped'}, ${number(before)} as saved` };
}

/** How much of the day there is video of: a quarter of an hour missing isn't worth a word. */
function kept(trial: Trial): 'all' | 'some' {
  return trial.end_us - trial.start_us - trial.check!.kept_us > 15 * 60_000_000 ? 'some' : 'all';
}

const MINUTE = 60_000_000;
/** The video that was really looked at, of what is done: some couldn't be read, or was deleted meanwhile. */
const readOf = (check: TrialCheck): number => Math.max(0, check.done_us - check.unread_us);
/** Whether so much couldn't be read that it has to be said: a minute, or a tenth where there is little. */
const missed = (check: TrialCheck): boolean => check.unread_us >= Math.min(MINUTE, check.done_us / 10) && check.unread_us > 0;

/** "2 h 5 min", "37 minutes", "less than a minute": a length of video or a wait. */
function lengthWords(us: number): string {
  if (us < MINUTE) return 'less than a minute';
  const minutes = Math.round(us / MINUTE);
  if (minutes < 120) return plural(minutes, 'minute');
  const [hours, rest] = [Math.floor(minutes / 60), minutes % 60];
  return rest ? `${hours} h ${rest} min` : `${hours} hours`;
}

/** "14 of 37 minutes", "2 h 10 min of 24 hours": how far it is, or how much of it was read. */
function doneWords({ total_us }: TrialCheck, done: number): string {
  const minutes = (us: number) => Math.round(us / MINUTE);
  const total = Math.max(total_us, MINUTE);
  return total < 120 * MINUTE ? `${number(Math.min(minutes(done), minutes(total)))} of ${lengthWords(total)}` : `${done < MINUTE ? '0 minutes' : lengthWords(done)} of ${lengthWords(total)}`;
}

/** How the look at the day's video is doing, or what it came to. */
export function checkWords(trial: Trial, day: string): string {
  const check = trial.check!;
  const [of, name] = day === 'Yesterday' ? ['yesterday’s video', 'yesterday'] : [`the video of ${day}`, day];
  const done = doneWords(check, check.done_us);
  switch (check.state) {
    case 'queued': return `Another check is before this one. ${capital(of)} is next.`;
    case 'running': return `Checking ${of}: ${done}.${check.left_s ? ` ${check.left_s < 60 ? 'Less than a minute' : `About ${lengthWords(check.left_s * 1_000_000)}`} left.` : ''}`;
    case 'waiting': return `Waiting: the cameras need the detector. ${done} done.`;
    case 'paused': return `Paused at ${done}. The check ends if it stays paused for 10 minutes.`;
    case 'failed': return `The check stopped at ${done}: the video or the detector failed. What is said here is from before that.`;
    case 'stopped': return `The check ended at ${done}, because it was paused for 10 minutes. What is said here is from before that.`;
    case 'finished': break;
  }
  if (!check.total_us) return '';
  if (!readOf(check)) return `None of ${check.whole_day ? of : 'the video around the events'} could be read.`;
  const looked = lengthWords(readOf(check));
  if (!check.whole_day) return `Checked ${looked} of video around the events.`;
  if (kept(trial) === 'all') return missed(check) ? `Checked ${looked} of ${of}.` : `Checked all of ${of}.`;
  return `Checked ${looked} of video. The rest of ${name} has none, so what would have been found there can’t be known.`;
}

/** What to know about a look at the video: how far to trust it. */
export function checkNotes(trial: Trial): string[] {
  const check = trial.check!;
  const notes: string[] = [];
  const over = !looking(trial);
  if (readOf(check) && missed(check)) notes.push(`${capital(lengthWords(check.unread_us))} of the video couldn’t be read, so nothing is known about that time.`);
  if (over && check.no_video) notes.push(`${plural(check.no_video, 'event')} of those that might go ${check.no_video === 1 ? 'has' : 'have'} no video, so that stays open.`);
  if (over && check.not_found) notes.push(`${plural(check.not_found, 'event')} of those that might go ${check.not_found === 1 ? 'wasn’t' : 'weren’t'} found in the video as saved either, so that stays open.`);
  if (check.whole_day) notes.push('Both counts come from looking at the video again. That is not quite what the cameras saw live, so “as saved” can differ a little from Events.');
  if (check.no_close_up) notes.push('This camera also takes close-up looks, and the check doesn’t, so it can miss small things far away.');
  return notes;
}

/** Where a stretch of the day is on its bar, in hundredths of its width. */
export function onBar(span: TrialSpan, trial: Trial): { readonly left: number; readonly width: number } {
  const at = (us: number) => (Math.min(Math.max(us - trial.start_us, 0), trial.end_us - trial.start_us) / (trial.end_us - trial.start_us)) * 100;
  return { left: at(span.start_us), width: at(span.end_us) - at(span.start_us) };
}

/** The bar in words. */
export function barWords(trial: Trial): string {
  const check = trial.check!;
  return `${kept(trial) === 'all' ? 'There is video of the whole day' : `There is video of ${lengthWords(check.kept_us)} of the day`}. ${doneWords(check, readOf(check))} checked.`;
}

/** What looking at the video would answer, for the button that asks for it: none when the tracks say all there is. */
export function askVideo(tried: Tried, state: TryState): string | null {
  if (state.kind === 'video') return 'Check the Video';
  if (state.kind !== 'answer') return null;
  const { trial } = state;
  if (trial.check) return looking(trial) || trial.check.state === 'finished' ? null : 'Check Again';
  if ((tried !== 'mask' && tried !== 'confidence') || !dayKnown(trial)) return null;
  if (tried === 'mask' && trial.uncovered) return 'Check the Video';
  return trial.unsure || trial.stays_unsure ? 'Check Their Video' : null;
}

/** Before it is asked for. */
export const VIDEO_NEEDED: Readonly<Record<'confidence' | 'model' | 'mask', string>> = {
  confidence: 'What this would have found as well can only be told from the day’s video.',
  model: 'What another model finds can only be told from the day’s video.',
  mask: 'What would have been found under it can only be told from the day’s video.',
};
export const VIDEO_TAKES = 'All the video of that day is looked at again. For a whole day of it that can take several hours: how long on this server is shown once it has begun. It waits whenever the cameras need the detector.';
export const VIDEO_GOES_ON = 'You can close this page: the check goes on, overnight too. Ask for the same day again to see how far it is. Restarting the server ends it.';

/** A mask takes events away: how many go for certain, of how many. */
function maskWords(trial: Trial): Answer {
  const { goes, unsure, stays_unsure: open } = trial;
  const before = trial.before ?? 0;
  const things = `${before === 1 ? 'event' : 'events'}${trial.counted === 'motion' ? ' with only motion' : ''}`;
  // A smaller mask takes nothing away, but what it opens may add some (`effectWords` says so).
  if (!goes && !unsure && !open && trial.uncovered) return { text: before ? `The ${number(before)} ${things} ${before === 1 ? 'stays' : 'stay'}.` : `No ${things} as saved.` };
  if (!goes && !unsure && !open) return { text: before ? `Nothing changes: the same ${number(before)} ${things}.` : `Nothing changes: no ${things} either way.` };
  if (!goes) return { text: `None of the ${number(before)} ${things} is sure to go.` };
  return { ...(unsure || open ? { lead: 'At least' } : {}), number: number(goes), text: `of ${number(before)} ${things} ${goes === 1 ? 'goes' : 'go'}` };
}

/** What else the day says about a mask or a confidence: what can't be told, and the other sort of events. */
export function effectWords(tried: Tried, trial: Trial): string[] {
  const words: string[] = [];
  const { unsure, goes, also } = trial;
  if (trial.check?.whole_day) {
    if (tried === 'confidence' && goes && !looking(trial)) words.push('What goes may still be listed as motion.');
    if (tried === 'mask' && also && (also.before || also.new)) words.push(otherWords(also));
    return words;
  }
  // Once their video was checked, `checkNotes` says why some stay open.
  if (unsure && !(trial.check && !looking(trial))) {
    words.push(tried === 'mask'
      ? `${number(unsure)} ${goes ? 'more ' : ''}might go. What was kept of the day can’t tell.`
      : `${number(unsure)} of them might go too. What was kept of the day can’t tell.`);
  }
  if (trial.stays_unsure && !trial.uncovered && !looking(trial)) words.push('A mask hides movement too, so some that stay here might still go. Only their video can tell.');
  if (tried === 'confidence' && goes) words.push(`What goes may still be listed as motion.`);
  if (tried === 'mask' && also?.before) words.push(otherWords(also));
  if (trial.uncovered) words.push(`Part of what the saved mask covers is open with this one. ${VIDEO_NEEDED.mask.replace('under it', 'there')}`);
  return words;
}

/** A mask's effect on the other sort of events. */
function otherWords(also: NonNullable<Trial['also']>): string {
  const found = also.new ? ` ${number(also.new)} more would be found.` : '';
  if (!also.before) return found.trim();
  const all = also.counted === 'motion' ? plural(also.before, 'event with only motion', 'events with only motion')
    : plural(also.before, 'event with a person, vehicle or animal', 'events with a person, vehicle or animal');
  const [go, might] = [number(also.goes), number(also.unsure)];
  if (!also.goes && !also.unsure) return `The ${all} ${also.before === 1 ? 'stays' : 'stay'}.${found}`;
  return `Of the ${all}, ${also.goes ? `${go} ${also.goes === 1 ? 'goes' : 'go'}` : ''}${also.goes && also.unsure ? ' and ' : ''}${also.unsure ? `${might} ${also.goes ? 'more ' : ''}might` : ''}${also.counted === 'motion' ? '' : ' go too, because the server looks more often where something moves'}.${found}`;
}

/** What the rules that name this zone would have sent. */
export function rulesWords(trial: Trial): string[] {
  return trial.rules.map((rule) => `The rule “${rule.name}” would have sent ${rule.after === rule.before
    ? rule.after ? `the same ${plural(rule.after, 'alert')}` : 'no alerts, as now'
    : `${plural(rule.after, 'alert')} in place of ${number(rule.before)}`}.`);
}

/** Under a zone's pictures: a zone only sorts events. */
export function zoneNote(trial: Trial): string {
  const mask = 'To stop something being noticed at all, add a mask.';
  if (trial.goes === 1) return `That event stays in Events. It’s just not in this zone. ${mask}`;
  if (trial.goes) return `The ${number(trial.goes)} stay in Events. They’re just not in this zone. ${mask}`;
  return `A zone only says which events are in it. ${mask}`;
}

/** A moment of the day tried ("14:05"), or with its day when it is another ("14:05 on Mon 28"). Midnight at the day's end is "midnight". */
function moment(us: number, trial: Trial, timeZone: string, yesterday: string): string {
  if (us === trial.end_us) return 'midnight';
  const time = formatTime(us, timeZone);
  if (us >= trial.start_us && us < trial.end_us) return time;
  const day = localDateKey(localDateOf(us, timeZone));
  const today = localDateKey(addCalendarDays(parseDay(yesterday), 1));
  return `${time} ${day === today ? 'today' : day === yesterday ? 'yesterday' : `on ${dayName(day, yesterday)}`}`;
}

/** Most separate times told; more are counted. */
const MAX_GAPS = 3;

/** What isn't known, and since when what is saved has been so. `camera` names a camera when there are several. */
export function dayNotes(tried: Tried, trial: Trial, options: { readonly timeZone: string; readonly yesterday: string; readonly camera: (id: string) => string }): string[] {
  const { timeZone, yesterday } = options;
  const notes: string[] = [];
  // A look at the whole day's video doesn't go by when the server looked.
  if (trial.check?.whole_day) return notes;
  const at = (us: number) => moment(us, trial, timeZone, yesterday);
  const mode = modeUnknownWords(trial.mode_unknown_until_us, trial.end_us, timeZone);
  if (mode) notes.push(mode);
  if (dayKnown(trial)) {
    // The server is off for every camera at once: told once.
    const seen = new Set<string>();
    const gaps = trial.unknown.filter((gap) => {
      const key = gap.reason === 'server_off' ? `${gap.start_us}-${gap.end_us}` : `${gap.camera_id}-${gap.start_us}`;
      return !seen.has(key) && !!seen.add(key);
    });
    const several = trial.camera_ids.length > 1;
    const what = (gap: (typeof gaps)[number]) => (gap.reason === 'server_off' ? 'The server wasn’t running' : `Detection was off${several ? ` on ${options.camera(gap.camera_id)}` : ''}`);
    for (const gap of gaps.slice(0, gaps.length > MAX_GAPS ? MAX_GAPS - 1 : MAX_GAPS)) {
      notes.push(`${what(gap)} from ${at(gap.start_us)} to ${at(gap.end_us)}, so nothing is known about that time.`);
    }
    if (gaps.length > MAX_GAPS) notes.push(`There were ${gaps.length - MAX_GAPS + 1} more times like that.`);
  }
  if (trial.changed && trial.before !== null && trial.before !== undefined) {
    const { at_us, made } = trial.changed;
    const thing = THING[tried];
    notes.push(made
      ? `This ${thing} was made at ${at(at_us)}. “As saved” counts the whole day as if it had been there.`
      : `${capital(`this ${thing}`)} was changed at ${at(at_us)}. “As saved” counts the whole day with the ${thing} as it is now.`);
  }
  return notes;
}
const THING: Readonly<Record<Tried, string>> = { zone: 'zone', rule: 'rule', mask: 'mask', confidence: 'confidence', model: 'model' };

/** The lists under the answer, each with how many; none when there is nothing saved to compare with (one list then, without a name). */
export function tabsOf(tried: Tried, trial: Trial): readonly { readonly verdict: TrialVerdict; readonly label: string; readonly count: number }[] {
  if (trial.check?.whole_day) {
    return [
      { verdict: 'goes', label: 'No longer', count: trial.goes },
      { verdict: 'new', label: 'New', count: trial.new },
      { verdict: 'stays', label: 'Same', count: trial.stays },
    ];
  }
  if (tried === 'mask' || tried === 'confidence') {
    return [
      { verdict: 'goes', label: 'No longer', count: trial.goes },
      { verdict: 'unsure', label: 'Might go', count: trial.unsure },
      { verdict: 'stays', label: 'Same', count: trial.stays },
    ];
  }
  return [
    { verdict: 'goes', label: 'No longer', count: trial.goes },
    { verdict: 'new', label: 'New', count: trial.new },
    { verdict: 'stays', label: tried === 'zone' ? 'Still in' : 'Still sent', count: trial.stays },
  ];
}
