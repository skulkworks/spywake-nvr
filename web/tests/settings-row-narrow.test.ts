import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

// On a phone the Model menu, as wide as its longest choice, once ran past the edge of its row.
it('keeps a wide menu inside its row on a phone', () => {
  const source = readFileSync(new URL('../src/ui/settings/SettingsRow.svelte', import.meta.url), 'utf8');
  const narrow = source.split('@media (max-width: 699px)')[1]?.split('@media')[0] ?? '';
  expect(narrow).toMatch(/\n {4}\.control \{[^}]*max-width: 100%/);
  expect(narrow).toMatch(/\.control :global\(select\) \{[^}]*min-width: 0;[^}]*max-width: 100%/);
});
