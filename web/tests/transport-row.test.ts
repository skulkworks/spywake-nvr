// Previous and next clip stand on either side of play, and the steps around them. The order is in one list, which the apps' `TransportRowTests` reads too.
import { readFileSync } from 'node:fs';
import type { ComponentProps } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { liveView } from '../src/ui/camera-dock';
import { transportKey } from '../src/ui/camera-transport';
import CameraDock from '../src/ui/CameraDock.svelte';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { saving } from './save-offer';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const { row } = JSON.parse(read('../../shared-fixtures/transport.json')) as { row: { label: string; help?: string; key?: string }[] };
const nowUs = Date.UTC(2026, 11, 26, 15) * 1_000;
const view = liveView(nowUs, 3_600_000_000, 1_000);
const nothing = () => {};

function transport(props: { live?: boolean; speedInMore?: boolean; onstep?: (direction: -1 | 1) => void }): string {
  const { body } = render(CameraDock, { props: {
    arrangement: 'wide', view, settled: view, live: false, nowUs, coverage: prepareCoverageHistory({ items: [], footage: null, nowUs, loadedDays: new Set(), timeZone: 'UTC' }), gestures: true, pointer: 'mouse',
    timeZone: 'UTC', edgeChip: null, note: null, oncommit: nothing, onlive: nothing, ongolive: nothing, onzoom: nothing, onnote: nothing,
    onplay: nothing, onstep: nothing, speed: 4, saving: saving(), ...props,
  } as Partial<ComponentProps<typeof CameraDock>> as ComponentProps<typeof CameraDock> });
  return body.slice(body.indexOf('data-dock-transport'), body.indexOf('data-dock-actions'));
}
const labels = (html: string) => [...html.matchAll(/aria-label="([^"]+)"/g)].map((match) => match[1]!.replace(/^Speed .*/, 'Speed'));

describe('the camera timeline’s transport', () => {
  it('has the previous and next event around Play, inside the 30 s buttons', () => {
    const html = transport({});
    expect(labels(html)).toEqual(row.map((button) => button.label));
    for (const { help } of row) if (help) expect(html).toContain(`title="${help}"`);
  });

  it('leaves out only the speed where the row is short, and only these two in Events’ player', () => {
    expect(labels(transport({ speedInMore: true }))).toEqual(row.map((button) => button.label).filter((label) => label !== 'Speed'));
    expect(labels(transport({ onstep: undefined }))).toEqual(row.filter((button) => !button.key).map((button) => button.label));
  });

  it('has nothing next while live', () => {
    const disabled = (live: boolean) => [...transport({ live }).matchAll(/<button[^>]*data-step-event="(\w+)"[^>]*>/g)].filter(([tag]) => /\sdisabled/.test(tag)).map((match) => match[1]);
    expect(disabled(true)).toEqual(['next']);
    expect(disabled(false)).toEqual([]);
  });

  it('takes the same step as [ and ]', () => {
    const dock = read('../src/ui/CameraDock.svelte'), screen = read('../src/ui/CameraScreen.svelte');
    for (const [name, key] of [['previous', '['], ['next', ']']] as const) {
      const action = transportKey(key, false, true);
      if (action?.kind !== 'event') throw new Error(`${key} is no step`);
      expect(dock).toMatch(new RegExp(`data-step-event="${name}"[^\\n]* onclick=\\{\\(\\) => onstep\\(${action.direction}\\)\\}`));
    }
    expect(screen).toContain("else if (action.kind === 'event') stepEvent(action.direction);");
    expect(screen).toContain('onstep={embedded ? undefined : stepEvent}');
  });
});
