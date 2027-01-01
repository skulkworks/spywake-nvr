// The email when this server is down, on the Spywake+ page: what is shown in each state, rendered as the server renders
// it, and its words.
import { afterEach, describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import type { DownWatch, PlusAccess } from '../src/lib/sw/api';
import { addressStanding, DOWN_WATCH_HELP, DOWN_WATCH_OFFERED, downWatch, downWatchLine, suggested, tooMany } from '../src/ui/settings/down-watch';
import { NEEDS_PLUS, PLUS_OFFERED, plusAccess } from '../src/ui/settings/plus';
import { searchSettings, visibleSections } from '../src/ui/settings/sections';
import Harness from './harness/DownEmailsHarness.svelte';

const plus: PlusAccess = { offered: true, required: false, active: true, version: 1 };
const off: DownWatch = { offered: true, version: 1, enabled: false, addresses: [] };
const on: DownWatch = {
  ...off, enabled: true,
  addresses: [{ address: 'anna@example.com', state: 'confirmed' }, { address: 'ben@example.com', state: 'waiting' }, { address: 'eve@example.com', state: 'not_sent' }],
};

function page(watch: DownWatch | null, access: PlusAccess = plus) {
  downWatch.set(watch);
  plusAccess.set(access);
  const body = render(Harness).body.replace(/<style[\s\S]*?<\/style>/g, '');
  const tag = (pattern: RegExp) => body.match(pattern)?.[0] ?? '';
  return {
    text: body.replace(/<!--.*?-->/g, '').replace(/<[^>]+>/g, '|').replace(/\|[|\s]*/g, '|'),
    toggle: tag(/<input type="checkbox"[^>]*>/),
    field: tag(/<input[^>]*down-watch-address[^>]*>/),
  };
}

afterEach(() => {
  downWatch.set(null);
  plusAccess.set(null);
});

describe('the email when this server is down', () => {
  it('is not there before our service sends such emails', () => {
    expect(page(null).text).toBe('');
    expect(page({ ...off, offered: false }).text).toBe('');
  });

  it('is off at first, and says what is stored', () => {
    const { text, toggle, field } = page(off);
    expect(text).toContain(DOWN_WATCH_HELP);
    expect(toggle).not.toMatch(/checked|disabled/);
    expect(field).toBe('');
  });

  it('can’t be switched on without Spywake+, but off', () => {
    const without = { ...plus, active: false };
    const { text, toggle } = page(off, without);
    expect(text).toContain(NEEDS_PLUS);
    expect(toggle).toContain('disabled');
    const still = page(on, without);
    expect(still.text).toContain(`${NEEDS_PLUS} Until then, no emails are sent.`);
    expect(still.toggle).toContain('checked');
    expect(still.toggle).not.toContain('disabled');
  });

  it('says of each address how it stands, and takes up to three', () => {
    const { text, field } = page(on);
    expect(text).toMatch(/anna@example\.com\|Confirmed\|Remove\|/);
    expect(text).toMatch(/ben@example\.com\|Waiting for the link in the email to be opened\.\|Not confirmed\|Send Again\|Remove\|/);
    expect(text).toMatch(/eve@example\.com\|The email with the link couldn’t be sent, or the link has run out\.\|Not confirmed\|Send Again\|Remove\|/);
    expect(field).toBe('');
    const one = page({ ...on, addresses: on.addresses.slice(0, 1) });
    // The last one goes with the switch.
    expect(one.text).not.toContain('Remove');
    expect(one.text).toContain('Another address');
    expect(one.field).not.toBe('');
    expect(addressStanding({ address: 'a@example.com' })).toMatchObject({ tone: null, again: false });
  });

  it('says why it is off when nobody here switched it off, and when our service can’t be reached', () => {
    const gone: DownWatch = { ...off, problem: 'switched_off', addresses: [{ address: 'anna@example.com' }] };
    expect(downWatchLine(gone, plus)?.text).toContain('This was switched off');
    expect(page(gone).text).not.toContain('anna@example.com');
    expect([suggested(gone, 'me@example.com'), suggested(off, 'me@example.com'), suggested(off, undefined)]).toEqual(['anna@example.com', 'me@example.com', '']);
    expect(downWatchLine({ ...on, problem: 'unreachable' }, plus)?.text).toContain('Couldn’t reach our service');
    expect(downWatchLine(on, plus)).toBeNull();
  });

  it('says how long to wait after too many', () => {
    expect([tooMany(61), tooMany(60), tooMany(7200), tooMany(undefined)].map((text) => text.match(/ in (.*)\./)?.[1])).toEqual(['2 minutes', '1 minute', '2 hours', '1 hour']);
  });

  it('is found in search only where it is shown', () => {
    const found = (more: string[]) => searchSettings('server down', visibleSections('admin', [PLUS_OFFERED]), [PLUS_OFFERED, ...more]).map((hit) => hit.row?.id);
    expect(found([])).not.toContain('down-watch');
    expect(found([DOWN_WATCH_OFFERED])).toContain('down-watch');
  });
});
