// Settings → Backup, online storage: what a test and a refusal say, that nothing is called safe that isn't, and the key.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { BackupPlaceStatus, BackupPlaceTest } from '../src/lib/sw/api';
import { bannerWords, placeLines, placeRefusal } from '../src/ui/settings/event-backup';
import {
  bareAddress, companyAt, companyOf, keyFile, keyGroups, lastOf, lockLines, ONLINE, startingLimit, storeWhy, testLines,
} from '../src/ui/settings/online-store';

const HOUR = 3_600_000_000;
const now = { nowUs: Date.UTC(2026, 11, 28, 15, 0) * 1000, zone: 'Europe/London' };
const status = (over: Partial<BackupPlaceStatus> = {}): BackupPlaceStatus => ({
  id: 'p', state: 'ok', last_copy_us: now.nowUs - HOUR, waiting_events: 0, missed_events: 0, stored_events: 6, stored_bytes: 1, cleared_early: false,
  lock: 'copies', can_lift_lock: false, unlocked_events: 0, ...over,
});
const test = (over: Partial<BackupPlaceTest> = {}): BackupPlaceTest =>
  ({ can_add: true, can_read: true, can_delete: false, lock: 'copies', can_lift_lock: false, ...over });
const said = (over: Partial<BackupPlaceTest>, company = 'b2') => testLines(test(over), companyOf(company)).map((line) => `${line.tone}: ${line.text}`);

describe('trying a store out', () => {
  it('praises only what holds', () => {
    expect(said({}).slice(0, 2)).toEqual(['good: It can add and read.', 'good: Copies are locked for 30 days, and this key can’t undo that.']);
    expect(said({ lock: 'bucket' })[1]).toMatch(/^good: /);
    expect(said({ lock: 'bucket', can_lift_lock: true })[1]).toMatch(/^slow: .*this key can undo that/);
    expect(said({ can_delete: true, can_lift_lock: true })[1]).toMatch(/^slow: .*this key can undo that/);
    // A refused lock is said, with the store's own word and what to do there.
    const none = said({ lock: 'none', can_delete: true, lock_refusal: 'InvalidRequest' });
    expect(none[1]).toBe('slow: Copies wouldn’t be locked. Turn on Object Lock for the bucket. The storage said InvalidRequest.');
    expect(none[2]).toMatch(/^slow: .*could delete every copy/);
    expect(said({ lock: 'none' }, 'r2')[1]).toContain('bucket lock rule');
    expect(said({ lock: 'unseen' })[1]).toMatch(/^info: /);
    expect(said({ can_add: false, error: 'auth' })).toEqual([`slow: ${storeWhy({ error: 'auth' })}`]);
  });

  it('says when no rule deletes old copies, and claims nothing when the key may not look', () => {
    const last = (clears_copies: boolean | null) => said({ clears_copies }).at(-1);
    expect(last(false)).toMatch(/^slow: No rule of the bucket deletes old copies/);
    expect(last(true)).toMatch(/^good: /);
    expect(last(null)).toMatch(/^info: .*can’t show/);
  });

  it('leaves half the line to the house', () => {
    expect([startingLimit(21_400_000), startingLimit(900_000), startingLimit(null)]).toEqual([10_000_000, 1_000_000, 0]);
  });
});

describe('a place online', () => {
  const lines = (over: Partial<BackupPlaceStatus>) => placeLines(status(over), now, () => null, { kind: ONLINE }).map((line) => `${line.tone}: ${line.text}`);

  it('says what the storage said, never the disk’s words', () => {
    const refused = { state: 'failing', error: 'auth', waiting_events: 2, waiting_since_us: now.nowUs - 30 * HOUR };
    expect(lines(refused)[0]).toBe('slow: The storage refused the key. It may be mistyped, deleted, or made for another bucket. 2 events are waiting.');
    expect(lines({ state: 'failing', error: 'full' })[0]).not.toContain('disk');
    expect(lines({ state: 'failing', error: 'refused', error_detail: 'AccessDenied' })[0]).toContain('(AccessDenied)');
    expect(bannerWords('Backblaze', status(refused), now, { kind: ONLINE })?.text).toContain('refused the key');
    expect(placeRefusal({ reason: 'key_mistyped', message: '' })).toContain('last 8 letters');
  });

  it('says when only part of an event was kept', () => {
    expect(lines({ partial_events: 1 })).toContain('slow: Only part of 1 event was kept there. The rest was deleted here before it could be copied.');
    expect(lines({ partial_events: 0 })).toEqual(lines({}));
  });

  it('says when copies aren’t locked', () => {
    expect(lockLines(status({ lock: 'bucket', can_lift_lock: true }))[0].text).toContain('can undo that');
    expect(lockLines(status())).toEqual([{ tone: 'info', text: 'Copies can’t be deleted for 30 days.' }]);
    expect(lockLines(status({ lock: 'none', unlocked_events: 6 })).map((line) => line.tone)).toEqual(['slow']);
    expect(lockLines(status({ unlocked_events: 3, lock_refusal: 'AccessDenied' }))[1])
      .toEqual({ tone: 'slow', text: '3 copies aren’t locked against deletion. The storage said AccessDenied.' });
  });

  it('knows a company by its address', () => {
    expect(['https://s3.us-west-004.backblazeb2.com', 'abc.r2.cloudflarestorage.com', 'http://nas.local:9000'].map((at) => companyAt(at).id)).toEqual(['b2', 'r2', 'other']);
    expect(bareAddress('https://s3.example.com')).toBe('s3.example.com');
  });
});

describe('the backup key', () => {
  // The example key of the age specification.
  const key = 'AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR';
  it('is shown whole', () => {
    expect(keyGroups(key)[0]).toBe('AGE-SECRET-KEY-PQ-1');
    expect(keyGroups(key).join('')).toBe(key);
    expect(keyGroups(key).slice(-2).join('')).toBe(lastOf(key));
    expect(keyFile(key, '29 December 2026').split('\n')).toContain(key);
  });

  // Typing the last letters of the key back was more trouble than it was worth.
  it('is never typed back: copying or saving it is enough to go on', () => {
    const step = readFileSync(new URL('../src/ui/settings/BackupKeyStep.svelte', import.meta.url), 'utf8');
    expect(step).not.toMatch(/<input/);
    expect(step.match(/kept = true/g)).toHaveLength(3);
    expect(step).toMatch(/disabled=\{!key \|\| !kept/);
  });
});
