// Home and Away: one switch for the whole server that decides which alert rules work, and
// nothing else: at Away all of them, at Home those with Also when home. What it says, on the first screen's button and in Settings → Notifications, as plain TypeScript tested
// without a browser. The apps say the same (`HouseModeWords.swift`): the same words, order and icons. It is never called
// arming, and nothing here promises an alarm.
import type { HouseMode, ModeRules, ModeState, ModeSwitch, NotificationRule, NotificationSchedule, SwitchedBy } from '../lib/sw/api';
import { ICONS } from './grid-icons';
import { addCalendarDays, formatTime, localDateKey, localDateOf, localDayKeyOf, zonedParts } from './timeline/timezone';

export const MODES_CAPABILITY = 'modes.v1';

/** Home, then Away: everywhere in this order. */
export const MODES: readonly { readonly mode: HouseMode; readonly label: string; readonly icon: string; readonly about: string }[] = [
  { mode: 'home', label: 'Home', icon: ICONS.home, about: 'Somebody is in.' },
  { mode: 'away', label: 'Away', icon: ICONS.away, about: 'The house is empty.' },
];
export const modeLabel = (mode: HouseMode): string => (mode === 'away' ? 'Away' : 'Home');
export const modeIcon = (mode: HouseMode): string => (mode === 'away' ? ICONS.away : ICONS.home);

export const HOME_AND_AWAY = 'Home and away';
export const HOME_AND_AWAY_NOTE = 'At Home alerts are quiet, except from rules with Also when home on. This changes which alerts you get, not what is recorded. It isn’t an alarm system: nobody is called, and nothing is sent while the power, the network or this server is down.';
export const NOT_CONNECTED = 'Not connected';
export const NOT_SWITCHED = 'Couldn’t switch. Try again.';
export const NOT_ALLOWED = 'An administrator can let you switch it.';
export const NOBODY_YET = 'Nobody has switched yet.';
export const NO_RULE = 'No alert rule is on.';

/** Whether an alert rule is on. Without one the button would do nothing, and isn't there. */
export const modeUsed = (rules: ModeRules): boolean => rules.total > 0;

/** What the rules do in a mode: "Alerts are quiet, except 1.", "All 5 alert rules work.". */
export function rulesWords(mode: HouseMode, rules: ModeRules): string {
  const works = rules[mode];
  if (rules.total === 0) return '';
  if (works === 0) return 'Alerts are quiet.';
  const quiet = rules.total - works;
  // At Away only a rule for Home alone is quiet.
  if (quiet) return mode === 'home' ? `Alerts are quiet, except ${works}.` : quiet === 1 ? '1 alert rule is quiet.' : `${quiet} alert rules are quiet.`;
  return works === 1 ? 'The alert rule works.' : `All ${works} alert rules work.`;
}

/** When Away begins, while it is chosen and hasn't yet; null otherwise. */
export const startsAt = (state: ModeState, nowUs: number): number | null =>
  (state.mode === 'away' && state.from_us != null && state.from_us > nowUs ? state.from_us : null);

/** The mode that holds now: Home until a chosen Away has begun. */
export const modeNow = (state: ModeState, nowUs: number): HouseMode => (startsAt(state, nowUs) === null ? state.mode : 'home');

/** "on an iPhone", "in Safari on a Mac", "in Firefox on Windows", "on Kitchen iPad": the name a device signed in with. */
export function onDevice(name: string): string {
  const at = (system: string) => ({ iPhone: 'on an iPhone', iPad: 'on an iPad', Mac: 'on a Mac' } as Record<string, string>)[system] ?? `on ${system}`;
  const browser = /^(Edge|Opera|Samsung Internet|Firefox|Chrome|Safari|Browser) on (.+)$/.exec(name);
  if (browser) return `${browser[1] === 'Browser' ? 'in a browser' : `in ${browser[1]}`} ${at(browser[2])}`;
  if (name === 'Web browser') return 'in a browser';
  return at(name);
}

type Switched = { readonly by?: SwitchedBy | null; readonly by_name?: string | null; readonly by_device?: string | null };
/** "Sam, on an iPhone"; a key's name alone. */
const switcher = ({ by_name, by_device }: Switched) => `${by_name ?? 'somebody'}${by_device ? `, ${onDevice(by_device)}` : ''}`;

/** The day a moment is on, for a person now: '' today, "yesterday", "3 Dec", or "3 Dec 2025" of another year. */
export function dayWords(atUs: number, nowUs: number, zone: string): string {
  const today = localDateOf(nowUs, zone);
  const day = localDayKeyOf(atUs, zone);
  if (day === localDateKey(today)) return '';
  if (day === localDateKey(addCalendarDays(today, -1))) return 'yesterday';
  const at = zonedParts(atUs, zone);
  return `${at.day} ${at.monthShort}${at.year === today.year ? '' : ` ${at.year}`}`;
}

/** "Away starts at 08:47". */
export const startsWords = (atUs: number, zone: string): string => `Away starts at ${formatTime(atUs, zone)}`;

/** "Switched at 08:42 by Sam, on an iPhone.", "Switched yesterday at 17:20 by Kim, …", "Switched on 3 Dec at 17:20 by Kim, …". */
export function switchedWords(state: ModeState, nowUs: number, zone: string): string {
  if (state.at_us == null) return NOBODY_YET;
  const day = dayWords(state.at_us, nowUs, zone);
  const on = day === '' ? '' : day === 'yesterday' ? ' yesterday' : ` on ${day}`;
  return `Switched${on} at ${formatTime(state.at_us, zone)} by ${switcher(state)}.`;
}

/** "Since 08:47. Switched by Sam, on an iPhone.", "Starts at 08:47. …", "Since yesterday, 17:20. …". */
export function sinceWords(state: ModeState, nowUs: number, zone: string): string {
  if (state.from_us == null) return NOBODY_YET;
  const time = formatTime(state.from_us, zone);
  const day = dayWords(state.from_us, nowUs, zone);
  const when = startsAt(state, nowUs) !== null ? `Starts at ${time}` : `Since ${day ? `${day}, ` : ''}${time}`;
  return `${when}. Switched by ${switcher(state)}.`;
}

/** A row of the last switches: "Today 08:42 · Sam, iPhone", "3 Dec 17:20 · Kim, Safari on Mac". */
export function switchLine(each: ModeSwitch, nowUs: number, zone: string): string {
  const day = dayWords(each.at_us, nowUs, zone);
  const when = day === '' ? 'Today' : day === 'yesterday' ? 'Yesterday' : day;
  return `${when} ${formatTime(each.at_us, zone)} · ${[each.by_name, each.by_device].filter(Boolean).join(', ')}`;
}

// --- A rule ---------------------------------------------------------------------------------------------------------

export const ALSO_WHEN_HOME = 'Also when home';
export const ALSO_WHEN_HOME_HELP = 'Without this, the rule is quiet at Home.';
/** Made with an earlier version or through the API. */
export const ONLY_WHEN_HOME = 'Only when home';

/** When a rule works by the mode: at Away, as a new one does; always, with Also when home; or at Home alone. */
export type RuleWhen = 'always' | HouseMode;
export function ruleWhen(rule: Pick<NotificationRule, 'modes'>): RuleWhen {
  const modes = rule.modes ?? [];
  return modes.length === 1 ? modes[0] : 'always';
}
/** What a rule stores for its switch: on is an empty list, which says so rather than leaving the server's as it is. */
export const alsoWhenHome = (on: boolean): HouseMode[] => (on ? [] : ['away']);

const WEEK = { Mon: 'mon', Tue: 'tue', Wed: 'wed', Thu: 'thu', Fri: 'fri', Sat: 'sat', Sun: 'sun' } as const;
/** Whether a schedule holds at a moment; one there isn't always does. */
export function scheduleHolds(schedule: NotificationSchedule | null | undefined, atUs: number): boolean {
  if (!schedule) return true;
  const at = zonedParts(atUs, schedule.zone);
  const minute = at.hour * 60 + at.minute;
  return schedule.intervals.some((each) => each.day === WEEK[at.weekday as keyof typeof WEEK] && each.start_minute <= minute && minute < each.end_minute);
}

/** Whether a rule works right now, and why: under its When. */
export function ruleNowWords(rule: Pick<NotificationRule, 'enabled' | 'modes' | 'schedule'>, state: ModeState, nowUs: number, zone: string): string {
  if (!rule.enabled) return 'This rule is off.';
  const when = ruleWhen(rule);
  const timed = scheduleHolds(rule.schedule, nowUs);
  if (when === 'always') {
    if (!rule.schedule) return 'This rule works all the time.';
    return timed ? 'It is one of its times now, so this rule works.' : 'It isn’t one of its times now, so this rule is quiet.';
  }
  const starts = startsAt(state, nowUs);
  if (starts !== null && timed) return `${startsWords(starts, zone)}. This rule ${when === 'away' ? 'works from then on' : 'works until then'}.`;
  const now = modeNow(state, nowUs);
  if (now !== when) return `It is ${modeLabel(now)} now, so this rule is quiet.`;
  return timed ? `It is ${modeLabel(now)} now, so this rule works.` : `It is ${modeLabel(now)} now, but not one of its times, so this rule is quiet.`;
}

/** When a rule asks for a mode and has times. */
export const bothWords = (mode: HouseMode): string => `Both have to be true: it is ${modeLabel(mode)}, and the time is right.`;

/** A day of a trial, or the first part of it, when nobody had switched yet; null when all of it is known. */
export function modeUnknownWords(untilUs: number | null | undefined, endUs: number, zone: string): string | null {
  if (untilUs == null) return null;
  const until = untilUs < endUs ? ` until ${formatTime(untilUs, zone)}` : ' then';
  return `Nobody had switched between Home and Away${until}, so ${untilUs < endUs ? 'up to that moment it is tried' : 'it is tried'} as if it always worked.`;
}
