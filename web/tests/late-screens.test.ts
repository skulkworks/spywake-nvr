// A screen's files that don't come (late-screens.ts): the page loads itself again once for each build, and says why when it doesn't.
import { expect, it } from 'vitest';
import { recover } from '../src/ui/late-screens';

function page({ answers = true, build = 'index-1.js', kept = new Map<string, string>() } = {}) {
  const made = {
    reloads: 0, kept,
    answers: async () => answers, build,
    storage: () => ({ getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => { kept.set(key, value); } }),
    reload: () => { made.reloads++; },
  };
  return made;
}

it('reloads after an update, once for each build', async () => {
  const old = page();
  expect(await recover(() => true, old)).toBeNull();
  expect(old.reloads).toBe(1);
  const again = page({ kept: old.kept });
  expect(await recover(() => true, again)).toBe('failed');
  expect(again.reloads).toBe(0);
  const next = page({ build: 'index-2.js', kept: old.kept });
  expect(await recover(() => true, next)).toBeNull();
  expect(next.reloads).toBe(1);
});

it('says so instead while the server is lost, while it may not reload, or with nowhere to note that it did', async () => {
  const lost = page({ answers: false });
  expect(await recover(() => true, lost)).toBe('offline');
  const busy = page();
  expect(await recover(() => false, busy)).toBe('failed');
  const blocked = { ...page(), storage: () => { throw new Error('blocked'); } };
  expect(await recover(() => true, blocked)).toBe('failed');
  expect([lost.reloads, busy.reloads, blocked.reloads, lost.kept.size, busy.kept.size]).toEqual([0, 0, 0, 0, 0]);
});
