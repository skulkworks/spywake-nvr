import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

// 26 December 2026: the apps have "All events" beside a camera's events heading, and the web had it on an upright phone only.
it('has All events beside the heading of a camera’s events, as the apps do', () => {
  const list = read('../src/ui/CameraEventsList.svelte');
  const link = /\{#snippet allEvents\(\)\}[\s\S]*?\{\/snippet\}/.exec(list)?.[0];
  expect(link).toMatch(/href=\{allEventsHref\}[\s\S]*<\/svg>All events<\/a>/);
  expect(/<div class="head">[\s\S]*?<\/div>/.exec(list)?.[0]).toMatch(/<\/h2>\s*\{@render allEvents\(\)\}/);
  // Everywhere but in the event player, which is in Events already: it has no list.
  expect(read('../src/ui/CameraScreen.svelte')).toMatch(/const eventsMounted = \$derived\([^\n]*&& !embedded &&/);
});
