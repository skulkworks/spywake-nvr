import { describe, expect, it, vi } from 'vitest';
import removalCountFixture from '../../crates/sw-api/fixtures/removal-count.json';
import removalFixture from '../../crates/sw-api/fixtures/removal.json';
import type { Health, Removal, RemovalCount, StreamState } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import {
  CHANGE_UNCONFIRMED, CHANGED_ELSEWHERE, REMOVING_LINE, camerasSettingsShown, changeCameraState, changeOutcome, countLines,
  countOutOfDate, cameraRead, rowState,
  dateText, hoursText, progressLines, removedToast, removeOutcome, sizeText, stateWords,
} from '../src/ui/settings-cameras';

const countFixture = removalCountFixture as unknown as RemovalCount;
const removal = (removalFixture.resource.data as unknown) as Removal;
// 16 December 2026, midday UTC.
const NOW_US = Date.UTC(2026, 11, 16, 12) * 1000;
const day = (y: number, m: number, d: number) => Date.UTC(y, m - 1, d, 12) * 1000;
const HOUR_US = 3_600_000_000;

function count(parts: { footage?: Partial<RemovalCount['footage']>; events?: Partial<RemovalCount['events']>; rules?: Partial<RemovalCount['rules']> } = {}): RemovalCount {
  return {
    footage: { recorded_us: 0, bytes: 0, first_us: null, last_us: null, quarantined: 0, at_least: false, locations: [], ...parts.footage },
    events: { count: 0, first_us: null, last_us: null, at_least: false, ...parts.events },
    pictures: { bytes: null },
    rules: { changed: [], turned_off: [], ...parts.rules },
  } as RemovalCount;
}

const rule = (name: string) => ({ id: name, name });
const location = (name: string, reason: 'away' | 'checking' | null) => ({
  location_id: name, name, recorded_us: 0, bytes: 0, first_us: null, last_us: null, quarantined: 0, at_least: reason !== null, reason,
});

describe('the figures the Remove dialog writes', () => {
  it.each([
    [0, 'less than an hour'],
    [0.09 * HOUR_US, 'less than an hour'],
    [0.1 * HOUR_US, '0.1 hours'],
    [HOUR_US, '1 hour'],
    [1.04 * HOUR_US, '1 hour'],
    [1.5 * HOUR_US, '1.5 hours'],
    [9.94 * HOUR_US, '9.9 hours'],
    [9.96 * HOUR_US, '10 hours'],
    [142 * HOUR_US, '142 hours'],
    [1234.4 * HOUR_US, '1,234 hours'],
  ])('hours: %d µs → %s', (us, text) => expect(hoursText(us)).toBe(text));

  it.each([
    [400_000, '1 MB'],
    [740e6, '740 MB'],
    [1e9, '1 GB'],
    [1.26e9, '1.3 GB'],
    [9.94e9, '9.9 GB'],
    [9.96e9, '10 GB'],
    [196.49e9, '196 GB'],
    [2_345e9, '2,345 GB'],
  ])('sizes: %d bytes → %s', (bytes, text) => expect(sizeText(bytes)).toBe(text));

  it('writes a date without the year in this year and with it otherwise, in the server zone', () => {
    expect(dateText(day(2026, 11, 16), NOW_US, 'UTC')).toBe('16 Nov');
    expect(dateText(day(2025, 11, 16), NOW_US, 'UTC')).toBe('16 Nov 2025');
    // 23:30 UTC on 31 December is already 1 January in Auckland.
    expect(dateText(Date.UTC(2026, 11, 31, 23, 30) * 1000, NOW_US, 'Pacific/Auckland')).toBe('1 Jan 2027');
  });
});

describe('the Remove dialog lines', () => {
  it('reads the fixture: footage as a lower bound, events, rules, quarantine and each lower-bound reason', () => {
    expect(countLines(countFixture, NOW_US, 'UTC')).toEqual([
      { kind: 'footage', text: 'At least 142 hours of footage, 22 Nov – 22 Dec (196 GB)' },
      { kind: 'events', text: '1,204 events, 23 Nov – 21 Dec, with their pictures' },
      { kind: 'settings', text: 'Its zones, masks and settings' },
      { kind: 'rules', text: 'The rule “Night person alert” watches only this camera and will be turned off' },
      { kind: 'changed', text: 'It’s taken out of the rule “Any person”' },
      { kind: 'quarantine', text: '3 damaged files are kept in quarantine and aren’t deleted.' },
      { kind: 'lower-bound', text: 'Footage on “Disk Two 2TB” can’t be counted because the drive isn’t connected. It will be deleted when it’s back.' },
      { kind: 'lower-bound', text: '“Archive SSD” is still being checked, so its footage may be more than counted. All of it will be deleted.' },
    ]);
  });

  it('says nothing is there, and names one day once', () => {
    expect(countLines(count(), NOW_US, 'UTC').map((line) => line.text)).toEqual(['No footage', 'No events', 'Its zones, masks and settings']);
    const oneDay = count({
      footage: { recorded_us: 2 * HOUR_US, bytes: 3e9, first_us: day(2026, 12, 15), last_us: day(2026, 12, 15) + HOUR_US },
      events: { count: 1, first_us: day(2026, 12, 15), last_us: day(2026, 12, 15) },
    });
    expect(countLines(oneDay, NOW_US, 'UTC').map((line) => line.text).slice(0, 2)).toEqual([
      '2 hours of footage, on 15 Dec (3 GB)', '1 event on 15 Dec, with its pictures',
    ]);
  });

  it('counts several rules, one damaged file, and events that could not be read', () => {
    const lines = countLines(count({
      footage: { quarantined: 1, at_least: true, locations: [location('Disk Two 2TB', 'away')] },
      events: { count: null, at_least: true },
      rules: { turned_off: [rule('a'), rule('b')], changed: [rule('c'), rule('d'), rule('e')] },
    }), NOW_US, 'UTC');
    expect(lines.map((line) => line.text)).toEqual([
      'No footage counted',
      'Its zones, masks and settings',
      '2 rules watch only this camera and will be turned off',
      'It’s taken out of 3 other notification rules',
      '1 damaged file is kept in quarantine and isn’t deleted.',
      'Footage on “Disk Two 2TB” can’t be counted because the drive isn’t connected. It will be deleted when it’s back.',
      'The events couldn’t be counted. All of them will be deleted.',
    ]);
  });

  it('begins the events line "At least" when the count is a lower bound', () => {
    const lines = countLines(count({ events: { count: 12, first_us: day(2026, 12, 1), last_us: day(2026, 12, 9), at_least: true } }), NOW_US, 'UTC');
    expect(lines.find((line) => line.kind === 'events')?.text).toBe('At least 12 events, 1 Dec – 9 Dec, with their pictures');
  });
});

describe('the page’s own read of a camera after an answer that never came', () => {
  const item = (state: 'active' | 'hidden' | 'disabled' | undefined, version: number, enabled = true) =>
    ({ ok: true as const, value: { id: 'c', version, value: { state, enabled } }, headers: new Headers(), status: 200 });
  const api = (status: number) => ({ ok: false as const, kind: 'api' as const, code: 'unavailable' as const, error: { code: 'unavailable', message: 'x' }, status });

  it('is a read when the server answers with the camera: its state and version', () => {
    expect(cameraRead(item('hidden', 9))).toEqual({ kind: 'read', state: 'hidden', version: 9 });
    // A server from before camera states: `enabled` alone.
    expect(cameraRead(item(undefined, 4, false))).toEqual({ kind: 'read', state: 'disabled', version: 4 });
  });

  it('is the camera removed on a 404', () => {
    expect(cameraRead(api(404) as never)).toEqual({ kind: 'gone' });
  });

  it('is no read on a 503, another refusal, no answer or a reply it cannot read: asked again', () => {
    expect(cameraRead(api(503) as never)).toEqual({ kind: 'again' });
    expect(cameraRead(api(409) as never)).toEqual({ kind: 'again' });
    expect(cameraRead({ ok: false, kind: 'network', message: 'offline' })).toEqual({ kind: 'again' });
    expect(cameraRead({ ok: false, kind: 'protocol', message: 'bad', status: 502 })).toEqual({ kind: 'again' });
    expect(cameraRead(null)).toEqual({ kind: 'again' });
  });

  it('shows the row as read while the mirror is behind it, and the mirror’s state once it has caught up', () => {
    expect(rowState({ state: 'active', version: 7 }, { state: 'hidden', version: 8 })).toBe('hidden');
    expect(rowState({ state: 'active', version: undefined }, { state: 'hidden', version: 8 })).toBe('hidden');
    expect(rowState({ state: 'hidden', version: 8 }, { state: 'hidden', version: 8 })).toBe('hidden');
    expect(rowState({ state: 'disabled', version: 9 }, { state: 'hidden', version: 8 })).toBe('disabled');
    expect(rowState({ state: 'active', version: 7 }, undefined)).toBe('active');
  });
});

describe('the counted version', () => {
  it('stays current while the mirror has the version the figures were counted at', () => {
    expect(countOutOfDate(7, 7)).toBe(false);
  });

  it('is out of date when the mirror delivers another version, so the dialog counts again', () => {
    expect(countOutOfDate(7, 8)).toBe(true);
  });

  it('is out of date once a version arrives for a count asked before any was known', () => {
    expect(countOutOfDate(undefined, 3)).toBe(true);
  });

  it('is not out of date while the mirror has no version for the camera', () => {
    expect(countOutOfDate(7, undefined)).toBe(false);
    expect(countOutOfDate(undefined, undefined)).toBe(false);
  });
});

describe('a camera being removed', () => {
  it('reads the removal fixture: what is left, the location away and the quarantine', () => {
    expect(progressLines(removal)).toEqual([
      REMOVING_LINE,
      'At least 98 GB of footage left to delete.',
      '“Disk Two 2TB”: its footage will be deleted when the drive is connected.',
      '3 damaged files are kept in quarantine. The server doesn’t delete those.',
    ]);
  });

  it('says what waits: a location being checked, the pictures, one damaged file', () => {
    const waiting: Removal = {
      ...removal,
      footage: { ...removal.footage, bytes_left: 0, at_least: false, quarantined: 1, locations: [{ ...removal.footage.locations[0], name: 'Archive SSD', state: 'checking' }] },
      pictures: 'waiting',
    };
    expect(progressLines(waiting)).toEqual([
      REMOVING_LINE,
      '“Archive SSD”: waiting for the server to finish checking it.',
      'Its pictures will be deleted when the server can reach their folder.',
      '1 damaged file is kept in quarantine. The server doesn’t delete it.',
    ]);
  });

  it('names the first location away in the toast', () => {
    expect(removedToast('Front porch', removal)).toBe('Front porch was removed. Footage on “Disk Two 2TB” will be deleted when that drive is connected.');
    const none = { ...removal, footage: { ...removal.footage, locations: [] } };
    expect(removedToast('Front porch', none)).toBe('Front porch was removed. Its footage and events are being deleted.');
  });
});

describe('answers', () => {
  const api = (status: number, message = 'Nope.'): Result<never> => ({ ok: false, kind: 'api', code: 'unknown', error: { code: 'x', message } as never, status });

  it('maps a state change answer to the row line', () => {
    expect(changeOutcome({ ok: true, value: {}, status: 200 } as Result<unknown>)).toEqual({ kind: 'done' });
    expect(changeOutcome(api(412))).toEqual({ kind: 'changed-elsewhere', line: CHANGED_ELSEWHERE });
    // A 403 goes to the access check, with no line of its own.
    expect(changeOutcome(api(403))).toEqual({ kind: 'forbidden' });
    expect(changeOutcome(api(409, 'Camera is busy.'))).toEqual({ kind: 'refused', line: 'The server didn’t make the change: Camera is busy.' });
    expect(changeOutcome({ ok: false, kind: 'network', message: 'offline' } as Result<never>)).toEqual({ kind: 'unconfirmed', line: CHANGE_UNCONFIRMED });
    expect(changeOutcome({ ok: false, kind: 'protocol', message: 'bad', status: 502 } as Result<never>)).toEqual({ kind: 'unconfirmed', line: CHANGE_UNCONFIRMED });
    expect(changeOutcome({ ok: false, kind: 'protocol', message: 'bad', status: 400 } as Result<never>)).toEqual({ kind: 'refused', line: 'The server didn’t make the change: bad.' });
  });

  it('maps a removal answer', () => {
    expect(removeOutcome({ ok: true, value: { removal }, status: 200 } as Result<{ removal: Removal }>)).toEqual({ kind: 'removed', removal });
    expect(removeOutcome(api(412))).toEqual({ kind: 'changed' });
    expect(removeOutcome(api(403))).toEqual({ kind: 'forbidden' });
    expect(removeOutcome(api(409, 'Use the remove action'))).toEqual({ kind: 'refused', line: 'The server didn’t make the change: Use the remove action.' });
    expect(removeOutcome({ ok: false, kind: 'network', message: 'timeout' } as Result<never>)).toEqual({ kind: 'no-answer' });
  });

  it('sends the state alone against the camera version, and nothing without one', async () => {
    const putCameraState = vi.fn(async () => ({ ok: true, value: {}, status: 200 }) as Result<unknown>);
    expect(await changeCameraState({ putCameraState }, 'cam', 'hidden', 7)).toEqual({ kind: 'done' });
    expect(putCameraState).toHaveBeenCalledWith('cam', 'hidden', '"7"', expect.any(AbortSignal));
    expect((await changeCameraState({ putCameraState }, 'cam', 'hidden', undefined)).kind).toBe('refused');
    expect(putCameraState).toHaveBeenCalledTimes(1);
  });
});

describe('who sees Settings → Cameras', () => {
  it('shows it to admins', () => {
    expect(camerasSettingsShown({ session: { role: 'admin' } })).toBe(true);
    expect(camerasSettingsShown({ session: { role: 'viewer' } })).toBe(false);
    expect(camerasSettingsShown(null)).toBe(false);
  });
});

describe('the state in words', () => {
  const now = Date.UTC(2026, 11, 16, 12);
  const health = (state: StreamState): Health => {
    const stream = { state, since_us: (now - 60_000) * 1000, reconnects: 0, warnings: [], current_video: [], probe: { state: 'done' } };
    return { capabilities: [], streams: { main: stream, sub: stream } } as unknown as Health;
  };
  it.each([
    ['disabled', undefined, 'Off'],
    ['active', health('live'), 'Live'],
    ['hidden', health('connecting'), 'Connecting'],
    ['active', health('offline'), 'Offline'],
    ['active', undefined, 'No state yet'],
  ] as const)('%s with %o reads %s', (state, h, text) => expect(stateWords(state, h, now, 'UTC')).toBe(text));
});
