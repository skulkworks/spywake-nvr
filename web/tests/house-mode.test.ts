import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { ModeState, NotificationRule } from '../src/lib/sw/api';
import {
  ALSO_WHEN_HOME, alsoWhenHome, modeNow, MODES, MODES_CAPABILITY, modeUnknownWords, modeUsed, NO_RULE, onDevice, ruleNowWords, rulesWords, ruleWhen, scheduleHolds, sinceWords, startsAt, startsWords, switchedWords, switchLine,
} from '../src/ui/house-mode';
import { AWAY_OFFERED } from '../src/ui/settings/away';
import { putUserBody, switchModeChange, userFields } from '../src/ui/settings/people';
import { searchSettings, visibleSections } from '../src/ui/settings/sections';

const ZONE = 'America/Boise';
const MINUTE = 60_000_000;
/** Mon 28 December 2026, 08:42 in Boise. */
const AT = Date.UTC(2026, 11, 28, 15, 42) * 1_000;
const DAY = 1_440 * MINUTE;
const away: ModeState = {
  mode: 'away', from_us: AT + 5 * MINUTE, at_us: AT, by: 'person', by_name: 'Sam', by_device: 'iPhone', can_switch: true, rules: { total: 5, home: 3, away: 5 },
};
const home: ModeState = { ...away, mode: 'home', from_us: AT };
const never: ModeState = { mode: 'home', from_us: null, at_us: null, by: null, by_name: null, by_device: null, can_switch: false, rules: { total: 0, home: 0, away: 0 } };

// The apps' HouseModeTests holds the same words.
describe('what the button and its panel say', () => {
  // 29 December 2026: Home and Away works without any setup. The apps' HouseModeTests reads the same file.
  it('is there as soon as a rule is on, and says that alerts are quiet at Home and how many are not', () => {
    const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/home-away.json', import.meta.url), 'utf8')) as {
      noRule: string; cases: { rules: ModeState['rules']; button: boolean; home: string; away: string }[];
    };
    expect(NO_RULE).toBe(shared.noRule);
    for (const each of shared.cases) {
      const said = Object.fromEntries(MODES.map(({ mode }) => [mode, rulesWords(mode, each.rules)]));
      expect({ rules: each.rules, button: modeUsed(each.rules), ...said }).toEqual(each);
    }
  });
  it('is still Home until a chosen Away has begun', () => {
    expect([modeNow(away, AT), startsAt(away, AT)]).toEqual(['home', AT + 5 * MINUTE]);
    expect([modeNow(away, AT + 5 * MINUTE), startsAt(away, AT + 5 * MINUTE)]).toEqual(['away', null]);
    expect(startsWords(away.from_us!, ZONE)).toBe('Away starts at 08:47');
    expect(sinceWords(away, AT, ZONE)).toBe('Starts at 08:47. Switched by Sam, on an iPhone.');
    expect(sinceWords(away, AT + 6 * MINUTE, ZONE)).toBe('Since 08:47. Switched by Sam, on an iPhone.');
  });
  it('says who switched, on what and when', () => {
    expect(switchedWords(away, AT, ZONE)).toBe('Switched at 08:42 by Sam, on an iPhone.');
    expect(switchedWords(away, AT + DAY, ZONE)).toBe('Switched yesterday at 08:42 by Sam, on an iPhone.');
    expect(switchedWords(away, AT + 5 * DAY, ZONE)).toBe('Switched on 28 Dec 2026 at 08:42 by Sam, on an iPhone.');
    expect(sinceWords(home, AT + DAY, ZONE)).toBe('Since yesterday, 08:42. Switched by Sam, on an iPhone.');
    expect([switchedWords(never, AT, ZONE), sinceWords(never, AT, ZONE)]).toEqual(['Nobody has switched yet.', 'Nobody has switched yet.']);
    expect(switchLine({ ...away, from_us: AT, at_us: AT, by: 'person', by_name: 'Sam' }, AT, ZONE)).toBe('Today 08:42 · Sam, iPhone');
    expect(['iPad', 'Mac', 'Safari on iPhone', 'Chrome on Mac', 'Firefox on Windows', 'Browser on Linux', 'Web browser', 'Kitchen iPad'].map(onDevice)).toEqual([
      'on an iPad', 'on a Mac', 'in Safari on an iPhone', 'in Chrome on a Mac', 'in Firefox on Windows', 'in a browser on Linux', 'in a browser', 'on Kitchen iPad',
    ]);
  });
});

describe('when a rule works', () => {
  const rule = (modes: NotificationRule['modes'], start?: number, end?: number) => ({
    enabled: true, modes, schedule: start === undefined ? null : { zone: ZONE, intervals: [{ day: 'mon' as const, start_minute: start, end_minute: end! }] },
  });
  it('is at Away, always or at Home alone, and Also when home is stored as an empty list', () => {
    expect([undefined, null, [], ['away'], ['home'], ['home', 'away']].map((modes) => ruleWhen({ modes: modes as NotificationRule['modes'] })))
      .toEqual(['always', 'always', 'always', 'away', 'home', 'always']);
    expect([ALSO_WHEN_HOME, alsoWhenHome(true), alsoWhenHome(false)]).toEqual(['Also when home', [], ['away']]);
  });
  it('says whether it works now, by the mode and by its times', () => {
    const later = AT + 10 * MINUTE;
    const now = (r: ReturnType<typeof rule>, state = away, at = later) => ruleNowWords(r, state, at, ZONE);
    expect(now(rule([]))).toBe('This rule works all the time.');
    expect(now(rule(['away']))).toBe('It is Away now, so this rule works.');
    expect(now(rule(['home']))).toBe('It is Away now, so this rule is quiet.');
    expect(now(rule(['away']), home)).toBe('It is Home now, so this rule is quiet.');
    expect(now(rule(['away'], 480, 1080))).toBe('It is Away now, so this rule works.');
    expect(now(rule(['away'], 0, 60))).toBe('It is Away now, but not one of its times, so this rule is quiet.');
    expect(now(rule([], 0, 60))).toBe('It isn’t one of its times now, so this rule is quiet.');
    expect(now(rule(['away']), away, AT)).toBe('Away starts at 08:47. This rule works from then on.');
    expect(now(rule(['home']), away, AT)).toBe('Away starts at 08:47. This rule works until then.');
    expect(now({ ...rule(['away']), enabled: false })).toBe('This rule is off.');
    expect(scheduleHolds(rule([], 0, 522).schedule, AT)).toBe(false);
    expect(scheduleHolds(rule([], 522, 523).schedule, AT)).toBe(true);
  });
  it('says so where a past day isn’t known', () => {
    expect(modeUnknownWords(undefined, AT, ZONE)).toBeNull();
    expect(modeUnknownWords(AT, AT, ZONE)).toBe('Nobody had switched between Home and Away then, so it is tried as if it always worked.');
    expect(modeUnknownWords(AT, AT + DAY, ZONE)).toBe('Nobody had switched between Home and Away until 08:42, so up to that moment it is tried as if it always worked.');
  });
});

it('saves the right to switch, and leaves out one the server never said', () => {
  const kim = { name: 'Kim', role: 'viewer' as const, grants: [] };
  expect(putUserBody(kim)).toEqual(kim);
  const change = switchModeChange(true);
  expect(putUserBody(change.apply(kim)).can_switch_mode).toBe(true);
  expect([userFields(kim, 'can_switch_mode'), userFields(change.apply(kim), 'can_switch_mode')]).toEqual([false, true]);
});

it('finds both things called away, each with its help', () => {
  const found = (capabilities: string[]) => searchSettings('away', visibleSections('admin'), capabilities)
    .filter((hit) => hit.row && ['home-away', 'watch-away'].includes(hit.row.id)).map((hit) => [hit.section.label, hit.row!.title, Boolean(hit.row!.help)]);
  expect(found([MODES_CAPABILITY, AWAY_OFFERED])).toEqual([['Notifications', 'Home and away', true], ['Server', 'Watch from away in the apps', true]]);
});
