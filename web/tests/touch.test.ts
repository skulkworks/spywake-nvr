import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

const web = (name: string) => readFileSync(new URL(`../src/ui/${name}.svelte`, import.meta.url), 'utf8');

// 26 December 2026: found on an iPad and an iPhone.
it.each([['BoxesMenu', 'kbd'], ['ActionMenu', 'kbd'], ['EventsScreen', '\\.keys']])('%s names no keys on a touch screen', (name, keys) => {
  expect(web(name)).toMatch(new RegExp(`@media \\(pointer: coarse\\) \\{(?:[^{}]|\\{[^{}]*\\})*\\s${keys} \\{ display: none; \\}`));
});
