import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { foundLaterLine } from '../src/ui/events/found-later';

interface Shared {
  readonly zone: string;
  readonly lines: readonly { readonly name: string; readonly found: readonly ({ readonly at: string; readonly model: string } | null)[]; readonly says: string | null }[];
}
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/found-later.json', import.meta.url), 'utf8')) as Shared;

describe('what an event found later says', () => {
  for (const line of shared.lines) {
    it(line.name, () => {
      const events = line.found.map((found) => (found ? { found_later: { at_us: Date.parse(found.at) * 1000, model: found.model } } : {}));
      expect(foundLaterLine(events, shared.zone)).toBe(line.says);
    });
  }
});
