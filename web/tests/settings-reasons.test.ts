// The server's reason for a refusal in words. Each documented reason has its
// sentence, which the zones editor's and the location sheet's refusal lines name; without a reason, or with one the page
// doesn't know, they keep words of their own.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { ApiError, Storage } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { create, ItemWriter, type EngineContext } from '../src/ui/settings/engine';
import { PLACE_REASONS } from '../src/ui/settings/event-backup';
import { areaRefusal, REASONS, reasonWords } from '../src/ui/settings/lines';
import { FOLDER_REFUSED, locationRefusal } from '../src/ui/settings/storage';
import { reserveChange } from '../src/ui/settings/storage-data';

const refused = (status: number, code: string, extra: Partial<ApiError> = {}): Result<never> => {
  const error: ApiError = { code, message: 'Refused.', ...extra };
  return { ok: false, kind: 'api', code: 'unknown', error, status };
};

/** Every reason docs/api.md's "Refusal reasons" table names, read from the table itself so a new one isn't missed. */
function documentedReasons(): string[] {
  const doc = readFileSync(new URL('../../docs/api.md', import.meta.url), 'utf8');
  const table = doc.slice(doc.indexOf('## Refusal reasons'), doc.indexOf('## Notifications'));
  return table.split('\n').filter((line) => line.startsWith('| ') && !line.startsWith('| Reason') && !line.startsWith('| ---'))
    .flatMap((line) => line.split('|')[1].split('/').map((code) => code.trim()));
}

describe('a refusal’s reason in words', () => {
  it('every reason the API documents has one sentence, and nothing else does', () => {
    const documented = documentedReasons();
    expect(documented.length).toBeGreaterThan(30);
    // A place for backups has words of its own, for what only it can be refused for too.
    expect(documented.filter((reason) => !(reason in REASONS) && !(reason in PLACE_REASONS))).toEqual([]);
    expect(Object.keys(REASONS).filter((reason) => !documented.includes(reason))).toEqual([]);
    for (const [reason, words] of Object.entries(REASONS)) {
      expect(words, reason).toMatch(/^[A-Z].*\.$/);
      expect(words, reason).not.toMatch(/_/);
    }
  });

  it('is said only for a reason the page knows', () => {
    expect(reasonWords('crossing_edges')).toBe(REASONS.crossing_edges);
    expect(reasonWords('something_new')).toBeNull();
    expect(reasonWords(undefined)).toBeNull();
    expect(reasonWords(null)).toBeNull();
  });
});

describe('the zones editor’s refusal line', () => {
  const message = 'The outline’s edges cross or touch: the edge from point 1 to point 2 meets the edge from point 3 to point 4.';

  it('names each reason', () => {
    for (const [reason, words] of Object.entries(REASONS)) {
      expect(areaRefusal('zone', { message, reason })).toBe(`The server didn’t accept this zone. ${words}`);
    }
    expect(areaRefusal('mask', { message, reason: 'too_small' })).toBe('The server didn’t accept this mask. The outline is too small to cover anything.');
  });

  it('says the server’s message without a reason, or for a reason it doesn’t know', () => {
    const today = `The server didn’t accept this zone (${message.replace(/\.$/, '')}). Check its name and outline, then save again.`;
    expect(areaRefusal('zone', { message })).toBe(today);
    expect(areaRefusal('zone', { message, reason: 'something_new' })).toBe(today);
  });
});

describe('the location sheet’s refusal line', () => {
  it('names each reason', () => {
    for (const [reason, words] of Object.entries(REASONS)) {
      expect(locationRefusal({ code: 'invalid_value', message: 'Refused.', status: 422, reason }, []))
        .toBe(`The server didn’t accept this location. ${words}`);
    }
  });

  it('without a reason it knows: the folder line for a 422, nothing of its own for another', () => {
    expect(locationRefusal({ code: 'invalid_value', message: 'Refused.', status: 422 }, [])).toBe(FOLDER_REFUSED);
    expect(locationRefusal({ code: 'invalid_value', message: 'Refused.', status: 422, reason: 'something_new' }, [])).toBe(FOLDER_REFUSED);
    expect(locationRefusal({ code: 'conflict', message: 'Refused.', status: 409 }, [])).toBeNull();
  });

  it('a removal’s own words come first', () => {
    expect(locationRefusal({ code: 'in_use', message: 'Refused.', status: 409 }, ['Carport'])).toBe('Carport records here. Move it to another location first.');
  });
});

describe('the engine keeps the reason', () => {
  const context: EngineContext = { connected: () => true };
  const stored: Storage = { name: 'Footage', directory: '/Volumes/Footage', purpose: 'footage', reserve_bytes: 0 };
  const writer = (answer: Result<never>) => new ItemWriter<Storage>({
    read: async () => ({ ok: true, value: { version: 1, value: stored }, headers: new Headers(), status: 200 }),
    write: async () => answer,
    fields: (value, key) => value[key as keyof Storage],
  }, context, { version: 1, value: stored });

  it('on a refused save and a refused create', async () => {
    const saving = writer(refused(422, 'invalid_value', { reason: 'folder_missing', field: 'directory' }));
    expect(await saving.save(saving.begin(), reserveChange(1))).toEqual({ kind: 'refused', status: 422, code: 'invalid_value', message: 'Refused.', reason: 'folder_missing' });
    const made = await create<Storage>(context, { put: async () => refused(422, 'invalid_value', { reason: 'folder_not_empty' }), read: async () => refused(404, 'not_found') });
    expect(made).toEqual({ kind: 'refused', status: 422, code: 'invalid_value', message: 'Refused.', reason: 'folder_not_empty' });
  });

  it('and has none when the server sends none', async () => {
    const saving = writer(refused(422, 'invalid_value'));
    expect(await saving.save(saving.begin(), reserveChange(1))).toEqual({ kind: 'refused', status: 422, code: 'invalid_value', message: 'Refused.' });
    const nulled = writer(refused(422, 'invalid_value', { reason: null }));
    expect(await nulled.save(nulled.begin(), reserveChange(1))).toEqual({ kind: 'refused', status: 422, code: 'invalid_value', message: 'Refused.' });
  });
});
