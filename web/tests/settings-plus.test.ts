// Spywake+ on its settings page: the words of every state, the dot, the note where something needs it, and the section
// only where the server's service takes keys.
import { describe, expect, it } from 'vitest';
import type { PlusAccess } from '../src/lib/sw/api';
import { keyEnding, MOVE_TEXT, NEEDS_PLUS, needsPlus, PLUS_OFFERED, plusAddressed, plusAttention, plusStanding, REMOVE_TEXT } from '../src/ui/settings/plus';
import { sectionFor, visibleSections } from '../src/ui/settings/sections';

const none: PlusAccess = { offered: true, required: true, active: false, version: 1 };
const held: PlusAccess = { ...none, active: true, version: 2, key_ending: 'EFGH', status: 'active', until_us: 100, works_until_us: 200 };
const day = (us: number) => `day ${us}`;
const standing = (change: Partial<PlusAccess>) => plusStanding({ ...held, ...change }, day)!;

describe('Spywake+', () => {
  it('says how the key stands, and that recording goes on whenever something stops', () => {
    expect(plusStanding(none, day)).toBeNull();
    expect(standing({})).toMatchObject({ tone: 'good', label: 'Active until day 100', help: null, line: null, wantsKey: false });
    expect(standing({ until_us: undefined }).label).toBe('Active');
    expect(standing({ status: 'expired' })).toMatchObject({
      tone: 'slow', label: 'Ended on day 100', wantsKey: true,
      help: 'Alerts in the apps and watching from away work until day 200. Recording goes on as before.',
    });
    const over = { active: false } as const;
    for (const change of [{ status: 'expired', ...over }, { status: 'suspended', ...over }, { status: 'revoked', ...over }, over,
      { problem: 'unknown_key', ...over }] as const) {
      const said = standing(change);
      expect(said).toMatchObject({ tone: 'bad', wantsKey: true });
      expect(said.help).toContain('no longer work. Recording goes on as before.');
    }
    // The service gives no date once a key was put on hold or taken back.
    expect(standing({ status: 'revoked', works_until_us: undefined, ...over }).help).not.toMatch(/day|until/);
    expect(standing({ problem: 'unknown_key' }).help).toContain('work until day 200.');
  });

  it('names the other server, and offers to move the key from it', () => {
    const elsewhere = { active: false, status: undefined, problem: 'another_server' } as const;
    expect(standing({ ...elsewhere, server: 'abcdefgh23.spywake.me' })).toMatchObject({
      help: 'This key is in use on another server, abcdefgh23.spywake.me.', canMove: true,
    });
    expect(standing(elsewhere).help).toBe('This key is in use on another server.');
  });

  it('keeps what was known while the key can’t be checked', () => {
    expect(standing({ problem: 'unreachable' })).toMatchObject({
      tone: 'good', label: 'Active until day 100', wantsKey: false,
      line: { tone: 'slow', text: 'Couldn’t check the key just now. Nothing changes, and it is tried again by itself.' },
    });
  });

  it('has a dot once the key has ended or is used elsewhere, and none for a server without one', () => {
    const level = (plus: PlusAccess | null) => plusAttention(plus).level;
    expect([level(null), level(none), level(held), level({ ...held, problem: 'unreachable' })]).toEqual(['none', 'none', 'none', 'none']);
    expect(level({ ...held, status: 'expired' })).toBe('amber');
    expect(level({ ...held, active: false, problem: 'another_server' })).toBe('amber');
    expect(level({ ...held, offered: false, status: 'expired' })).toBe('none');
  });

  it('says that something needs it only while that is so', () => {
    expect(NEEDS_PLUS).toBe('Needs Spywake+ on this server.');
    expect([null, held, { ...none, required: false }, { ...none, offered: false }, none].map(needsPlus)).toEqual([false, false, false, false, true]);
  });

  it('is a section for administrators once keys can be entered, and is not there before', () => {
    const ids = (role: 'admin' | 'viewer', capabilities: string[]) => visibleSections(role, capabilities).map((section) => section.id);
    expect(ids('admin', ['server.plus.v1'])).not.toContain('plus');
    expect(ids('admin', [PLUS_OFFERED]).slice(-3)).toEqual(['server', 'plus', 'device']);
    expect(ids('viewer', [PLUS_OFFERED])).not.toContain('plus');
    expect(sectionFor(['plus'], 'admin', ['server.plus.v1']).kind).toBe('unknown');
  });

  it('waits at its own address for the first answer instead of calling it unknown', () => {
    expect([plusAddressed(null, true), plusAddressed(none, true)]).toEqual([true, true]);
    // Not an administrator or an older server, and a service that takes no keys.
    expect([plusAddressed(null, false), plusAddressed({ ...none, offered: false }, true)]).toEqual([false, false]);
  });

  it('names a typed key as the server names its own', () => {
    expect(keyEnding(' sw 2345 6789 abcd ef-gh ')).toBe('EFGH');
  });

  it('uses no word an owner would have to look up', () => {
    const problems = ['another_server', 'unknown_key', 'unreachable'] as const;
    const said = [MOVE_TEXT, REMOVE_TEXT, ...problems.map((problem) => JSON.stringify(standing({ problem })))].join(' ');
    expect(said).not.toMatch(/token|seat|instance|activat|licen[cs]e|relay/i);
  });
});
