// Settings → Backup's words for each state of a place, when it asks for attention, and what its controls change.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { BackupPlace, BackupPlaceStatus, BackupSettings } from '../src/lib/sw/api';
import {
  backupAttention, bannerWords, chipChange, copiedChips, nothingChosen, pauseChange, placeLines, placeRefusal, placeTag, sayCopied, suggestedName,
} from '../src/ui/settings/event-backup';
import { sectionFor, visibleSections } from '../src/ui/settings/sections';

const HOUR = 3_600_000_000;
const now = { nowUs: Date.UTC(2026, 11, 28, 15, 0) * 1000, zone: 'Europe/London' };
const at = (hoursAgo: number) => now.nowUs - hoursAgo * HOUR;
const status = (over: Partial<BackupPlaceStatus> = {}): BackupPlaceStatus => ({
  id: 'p', state: 'ok', error: null, failing_since_us: null, next_try_us: null, folder: '/Volumes/Attic/Spywake Backup',
  last_copy_us: at(2 / 60), last_camera_id: 'c', waiting_events: 0, waiting_bytes: null, waiting_since_us: null, oldest_lost_us: null,
  missed_events: 0, missed_last_us: null, stored_events: 640, stored_bytes: 5_200_000_000, oldest_copy_us: at(2000), cleared_early: false,
  free_bytes: null, ...over,
});
const text = (over: Partial<BackupPlaceStatus>, linux = false) =>
  placeLines(status(over), now, () => 'Driveway', { linux }).map((line) => `${line.tone}: ${line.text}`);

describe('how a place is doing', () => {
  it('says that old events wait while somebody watches from away', () => {
    expect(placeLines(status({ state: 'making_way', waiting_events: 2 }), now, () => null)).toEqual([
      { tone: 'info', text: '2 events are waiting. Only new events are copied while somebody watches from away.' },
    ]);
  });

  it('says each state in words', () => {
    expect(text({})).toEqual(['good: Up to date. Last copy: Driveway, 2 minutes ago.']);
    expect(text({ last_copy_us: null, last_camera_id: null })).toEqual(['good: Up to date. There was nothing to copy yet.']);
    expect(text({ waiting_events: 12, waiting_bytes: 96_000_000 })).toEqual(['info: Copying. 12 events are waiting, about 96 MB.']);
    expect(text({ state: 'behind', waiting_events: 1, last_copy_us: at(24) }))
      .toEqual(['slow: Behind. 1 event is waiting. The last copy was yesterday at 15:00.']);
    expect(text({ state: 'off', stored_events: 1 })).toEqual(['info: Paused. 1 copy stays there until its time is over.']);
    expect(placeTag(status())).toBeNull();
    // No green tick before the first look, or when nothing can be copied.
    expect(text({ state: 'checking' })).toEqual(['info: Checking…']);
    expect(text({ state: 'failing', error: 'server_error' })[0]).toContain('slow: The server can’t read or write its own list of copies');
    const none = { classes: [], left_objects: false, motion: false, cameras: [] };
    expect(placeLines(status(), now, () => null, { nothing: nothingChosen(none) })).toEqual([
      { tone: 'slow', text: 'Nothing is chosen under Events with, so no events are copied.' }]);
    expect(nothingChosen({ ...none, motion: true })).toBe(false);
  });

  it('says what is wrong, what waits and when it is lost here', () => {
    const away = { state: 'failing', error: 'not_connected', failing_since_us: at(3), waiting_events: 158, waiting_bytes: 1_100_000_000, oldest_lost_us: at(-50) };
    expect(text(away)).toEqual([
      'slow: The disk isn’t connected, or the folder isn’t there, since 12:00. 158 events are waiting, about 1.1 GB.',
      'slow: The footage of the oldest one waiting is deleted here in 2 days.',
    ]);
    expect(placeTag(status(away))).toBe('Not connected');
    expect(placeTag(status({ state: 'failing', error: 'full' }))).toBe('Not working');
    // The Mac's own privacy setting is named, and not on Linux.
    expect(text({ state: 'failing', error: 'not_allowed' })[0]).toContain('Files & Folders');
    expect(text({ state: 'failing', error: 'not_allowed' }, true)[0]).not.toContain('System Settings');
    expect(text({ state: 'failing', error: 'something_new' })[0]).toContain('The disk answered with an error.');
  });

  it('never hides an event that was lost, or a copy that went early', () => {
    expect(text({ missed_events: 3, missed_last_us: at(24) })).toContain(
      'slow: 3 events of the last 30 days were deleted here before they could be copied, the newest from yesterday at 15:00.');
    expect(text({ cleared_early: true, oldest_copy_us: at(24) })).toContain(
      'info: The disk is full, so its oldest copies go before their time. The oldest there is from yesterday at 15:00.');
  });
});

describe('attention', () => {
  const stuck = (hours: number, over: Partial<BackupPlaceStatus> = {}) =>
    status({ state: 'failing', error: 'not_connected', waiting_events: 2, waiting_since_us: at(hours), oldest_lost_us: at(-50), ...over });

  it('is a dot after an hour, and a banner after a day, while something waits', () => {
    expect(backupAttention(undefined, now.nowUs).level).toBe('none');
    expect(backupAttention([status({ state: 'failing', error: 'not_connected' }), stuck(0.9)], now.nowUs).level).toBe('none');
    expect(backupAttention([stuck(1.1)], now.nowUs).level).toBe('amber');
    expect(backupAttention([stuck(30, { state: 'off' })], now.nowUs).level).toBe('none');
    expect(bannerWords('Attic', stuck(23), now)).toBeNull();
    // Newer events get through while old ones wait.
    expect(bannerWords('Attic', stuck(25), now)?.lead).toBe('Some events have waited for “Attic” since yesterday at 14:00.');
    expect(bannerWords('Attic', stuck(25, { last_copy_us: at(26) }), now)).toEqual({
      lead: 'Nothing has reached “Attic” since yesterday at 14:00.',
      text: 'The disk isn’t connected, or the folder isn’t there. 2 events are waiting, and the oldest will be deleted here in 2 days.',
    });
  });
});

describe('the controls', () => {
  it('change only what was pressed', () => {
    const value: BackupSettings = { classes: [1, 2, 3], left_objects: false, motion: false, cameras: [] };
    expect(copiedChips(value).filter((chip) => chip.pressed).map((chip) => chip.label)).toEqual(['People', 'Vehicles', 'Animals']);
    expect(chipChange('2', false).apply(value)).toEqual({ ...value, classes: [1, 3] });
    expect(chipChange('motion', true).apply(value)).toEqual({ ...value, motion: true });
    expect(sayCopied({ ...value, cameras: ['a'] })).toBe('people, vehicles and animals from 1 camera');
  });

  it('name a place after its disk, and say a refusal in words', () => {
    expect([suggestedName('/Volumes/Attic/Copies'), suggestedName('/mnt/nas/copies'), suggestedName('')]).toEqual(['Attic', 'copies', '']);
    expect(placeRefusal({ reason: 'same_drive', message: '' })).toContain('same disk as the recordings');
    expect(placeRefusal({ message: 'Too many.' })).toBe('The server didn’t accept this: Too many.');
  });

  it('are there only on a server that makes copies', () => {
    const ids = visibleSections('admin', ['backup.v1']).map((section) => section.id);
    expect(ids[ids.indexOf('storage') + 1]).toBe('backup');
    expect(sectionFor(['backup'], 'admin')).toEqual({ kind: 'unknown' });
    expect(sectionFor(['backup'], 'viewer', ['backup.v1'])).toMatchObject({ kind: 'hidden' });
  });
});

// A backup can be paused without losing what was set up. "Copy events here" wasn't seen to be the way to do it.
describe('pausing a backup', () => {
  const read = (name: string) => readFileSync(new URL(`../src/ui/settings/${name}.svelte`, import.meta.url), 'utf8');
  it('is a button beside the place, and changes nothing else about it', () => {
    const place = { name: 'Backblaze', enabled: true, kind: 's3', settings: { bucket: 'b' } } as BackupPlace;
    expect(pauseChange(true).fields).toEqual(['enabled']);
    expect(pauseChange(true).apply(place)).toEqual({ ...place, enabled: false });
    expect(pauseChange(false).apply({ ...place, enabled: false })).toEqual(place);
    expect(read('BackupPage')).toContain("{value.enabled ? 'Pause' : 'Resume'}</button>");
  });
  it('is called Backup enabled where a place is edited', () => {
    for (const sheet of ['BackupStoreSheet', 'BackupPlaceSheet']) expect(read(sheet)).toContain('<span>Backup enabled<small>');
  });
});
