// A spywake.me name of one's own: the words of every state, of its end and of a change, what the field says about a name,
// and where there is only the way to Spywake+.
import { describe, expect, it } from 'vitest';
import type { OwnName, OwnNameReason, PlusAccess } from '../src/lib/sw/api';
import {
  afterKey, changeText, checkText, giveUpText, goesText, isOwnHost, keptText, OWN_NAME_OFFERED, ownNameEnd, ownNameShown, ownNameStanding, ownNameTurn, PUBLIC_TEXT,
} from '../src/ui/settings/own-name';
import { searchSettings, visibleSections } from '../src/ui/settings/sections';

const none: OwnName = { offered: true, version: 1, kept: [], unreachable: false };
const own: OwnName = { ...none, version: 2, name: 'birchwood', state: 'ready', url: 'https://birchwood.spywake.me:8765/' };
const plus: PlusAccess = { offered: true, required: false, active: true, version: 1 };
const day = (us: number) => `day ${us}`;
const time = (us: number) => `time ${us}`;

describe('a name of one’s own', () => {
  it('is offered with Spywake+, and otherwise in one line that leads there', () => {
    expect(ownNameShown(null, plus)).toBeNull();
    expect(ownNameShown({ ...none, offered: false }, plus)).toBeNull();
    expect(ownNameShown(none, plus)).toBe('names');
    expect(ownNameShown(none, { ...plus, active: false })).toBe('needs-plus');
    expect(ownNameShown(none, { ...plus, offered: false, active: false })).toBeNull();
    // It still works, or is kept, after the end.
    expect(ownNameShown(own, { ...plus, active: false })).toBe('names');
    expect(ownNameShown({ ...none, kept: [{ name: 'old', until_us: 5 }] }, { ...plus, active: false })).toBe('names');
  });

  it('says how far it is, and in every state but the last that the automatic address works', () => {
    expect(ownNameStanding(none)).toBeNull();
    expect(ownNameStanding(own)).toEqual({ tone: 'good', label: 'Working', help: null });
    for (const [state, label] of [
      ['dns', 'Setting up'], ['dns_failed', 'Trying again'], ['certificate', 'Getting a certificate'], ['certificate_failed', 'No certificate'],
      ['certificate_limit', 'Waiting for a certificate'],
    ] as const) {
      const said = ownNameStanding({ ...none, name: 'birchwood', state })!;
      expect(said.label).toBe(label);
      expect(said.help).toContain('The automatic address works all the while.');
    }
  });

  it('doesn’t say there is no certificate while the old one is still good', () => {
    const { url: _, ...bare } = own;
    expect(ownNameStanding({ ...bare, state: 'certificate_failed' })!.label).toBe('No certificate');
    expect(ownNameStanding({ ...own, state: 'certificate_failed' })).toMatchObject({ tone: 'slow', label: 'Renewal failed', help: expect.stringContaining('works in the meantime') });
  });

  it('gives the date it stops, and later the one until which it is kept', () => {
    expect(ownNameEnd(own, day)).toBeNull();
    expect(ownNameEnd({ ...own, stops_us: 30, kept_until_us: 120 }, day))
      .toBe('The subscription has ended. This name stops working on day 30. It is kept for you until day 120. Renew Spywake+ to keep it.');
    expect(ownNameEnd({ ...own, state: 'stopped', kept_until_us: 120 }, day))
      .toBe('The subscription has ended, so this name no longer works. It is kept for you until day 120. Renew the same subscription, and it comes back.');
    expect(keptText('day 9')).toBe('You had this name before. It no longer works, and is kept for you until day 9.');
  });

  it('says when the next change is possible, and on the first day until when a mistake can be put right', () => {
    expect(ownNameTurn(own, 50, day, time)).toEqual({ now: true, help: 'You can change it once in 30 days.' });
    expect(ownNameTurn({ ...own, change_from_us: 90 }, 50, day, time)).toEqual({ now: false, help: 'You can change it again from day 90.' });
    expect(ownNameTurn({ ...own, change_from_us: 90, correct_until_us: 60 }, 50, day, time))
      .toEqual({ now: true, help: 'For a typing mistake, you can still change it until time 60. After that, from day 90.' });
    expect(ownNameTurn({ ...own, change_from_us: 90, correct_until_us: 60 }, 60, day, time).now).toBe(false);
    expect(ownNameTurn({ ...own, change_from_us: 90 }, 90, day, time).now).toBe(true);
  });

  it('says of a typed name whether it can be had, and why not', () => {
    const said = (change: object) => checkText({ name: 'birchwood', result: 'free', ...change });
    expect(said({})).toEqual({ line: { tone: 'info', text: 'birchwood.spywake.me is free.' }, can: true });
    expect(said({ result: 'kept' })).toMatchObject({ can: true, line: { text: 'You had birchwood.spywake.me before. You can take it back.' } });
    expect(said({ result: 'yours' }).can).toBe(false);
    expect(said({ result: 'taken' })).toEqual({ line: { tone: 'bad', text: 'Somebody else has this name.' }, can: false });
    const reasons: OwnNameReason[] = ['too_short', 'too_long', 'characters', 'start', 'end', 'hyphens', 'automatic', 'ours', 'brand', 'offensive', 'other'];
    for (const reason of reasons) expect(said({ result: 'not_allowed', reason })).toMatchObject({ can: false, line: { tone: 'bad' } });
    expect(said({ result: 'not_allowed', reason: 'automatic' }).line.text).toContain('exactly ten characters');
    // A newer server's.
    expect(said({ result: 'not_allowed', reason: 'moon' }).line.text).toBe('This name isn’t allowed.');
  });

  it('says before the choice that the name is public, and what becomes of the old one', () => {
    expect(PUBLIC_TEXT).toBe('The name is public: every certificate is listed in open logs. Anybody can find a surname or a street in it.');
    expect(changeText(none)).toBeNull();
    expect(changeText(own)).toContain('birchwood.spywake.me stops working at once. It is kept for you for 90 days.');
    expect(giveUpText(own, day)).toContain('It is kept for you for 90 days.');
    expect(giveUpText(own, day)).toContain('The automatic address keeps working.');
    // It has stopped already, and part of the 90 days is over.
    expect(giveUpText({ ...own, state: 'stopped', kept_until_us: 20 }, day)).toBe('It stays kept for you until day 20. After that, anybody can have it.');
    expect(goesText(own)).toContain('The name stays with your subscription.');
    expect([goesText(null), goesText(none), goesText({ ...own, state: 'stopped' })]).toEqual([null, null, null]);
  });

  it('knows the page that is open at the name', () => {
    expect([isOwnHost(own, 'birchwood.spywake.me'), isOwnHost(own, 'abcdefgh23.spywake.me'), isOwnHost(none, 'birchwood.spywake.me')]).toEqual([true, false, false]);
  });

  it('takes a page that is open at the name to the automatic address when its key goes', () => {
    const [name, automatic] = ['birchwood.spywake.me', 'https://abcdefgh23.spywake.me:8765/'];
    expect(afterKey(own, name, automatic, 'ABCD', undefined)).toBe('https://abcdefgh23.spywake.me:8765/settings/plus');
    expect(afterKey(own, name, automatic, 'ABCD', 'EFGH')).toBe('https://abcdefgh23.spywake.me:8765/settings/plus');
    expect(afterKey(own, name, automatic, 'ABCD', 'ABCD')).toBeNull();
    expect(afterKey(own, '192.168.1.5', automatic, 'ABCD', undefined)).toBeNull();
    expect(afterKey(own, name, null, 'ABCD', undefined)).toBeNull();
  });

  it('is found by search only where there are names to choose', () => {
    const found = (capabilities: string[]) => searchSettings('vanity', visibleSections('admin', capabilities), capabilities).map((hit) => hit.row?.id);
    expect([found([]), found([OWN_NAME_OFFERED])]).toEqual([[], ['own-name']]);
  });
});
