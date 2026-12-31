// Everybody who uses the server can get at its source and its licence (AGPL): the note stands under the
// sections of Settings, which an admin, a viewer and a demo's visitor all have.
import { render } from 'svelte/server';
import { expect, it } from 'vitest';
import SettingsSidebar from '../src/ui/settings/SettingsSidebar.svelte';
import { visibleSections, type Role } from '../src/ui/settings/sections';
import { SOURCE_URL } from '../src/ui/source';

it.each<[Role | null, boolean]>([['admin', false], ['viewer', false], [null, true]])('leads %s to the source and the licence (demo: %s)', (role, demo) => {
  const { body } = render(SettingsSidebar, { props: { sections: visibleSections(role, [], demo), current: null, attention: new Map() } });
  const note = /<p[^>]*data-source-note[\s\S]*?<\/p>/.exec(body)![0];
  expect([...note.matchAll(/href="([^"]+)"/g)].map(([, href]) => href)).toEqual([SOURCE_URL, `${SOURCE_URL}/blob/main/LICENSE`]);
  expect(SOURCE_URL).toBe('https://github.com/skulkworks/spywake-nvr');
});
