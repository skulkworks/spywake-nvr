// The bar over the grid is as close to the Mac app's as makes sense, with the web client's own logo, and the logo, the icons
// and Cameras and Events stay where they are when a camera is opened. Both bars are rendered here as the pages have them.
import { readFileSync } from 'node:fs';
import { createRawSnippet } from 'svelte';
import { readable } from 'svelte/store';
import { render } from 'svelte/server';
import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';

const server = vi.hoisted(() => ({ role: 'admin', events: true }));
vi.mock('../src/ui/session-context', () => ({
  useSession: () => ({
    recorder: readable({ info: { id: 'a', timezone: 'UTC', capabilities: ['camera.states'], limits: {} }, session: { role: server.role, user_id: 'u' } }),
    events: readable(server.events ? {} : null), viewingRules: readable({ plainMotion: 'faint' }),
    connection: readable({ down: false, retryAt: null }), mode: readable(null), subscribe: () => () => {}, serverNowUs: () => 0,
  }),
}));
for (const screen of ['GridScreen', 'CameraPage', 'EventsScreen', 'KeysSheet', 'LinkBanner', 'BoxesMenu', 'settings/SettingsScreen']) vi.doMock(`../src/ui/${screen}.svelte`, () => ({ default: () => {} }));

vi.stubGlobal('document', { fullscreenElement: null, fullscreenEnabled: true, documentElement: { requestFullscreen() {} } });
vi.stubGlobal('location', { pathname: '/', search: '', hash: '', origin: 'http://127.0.0.1' });
vi.stubGlobal('window', { innerWidth: 1500, innerHeight: 900, addEventListener() {}, removeEventListener() {} });
afterAll(() => vi.unstubAllGlobals());

const { default: Frame } = await import('../src/ui/Frame.svelte');
const { default: CameraTools } = await import('../src/ui/CameraTools.svelte');
const { default: GridStrip } = await import('../src/ui/GridStrip.svelte');
const { gridOpening, gridTools, gridVisibility } = await import('../src/ui/grid-tools');
const { overviewAvailable } = await import('../src/ui/grid-overview');
const { arrangeMode } = await import('../src/ui/arrange-mode');
const source = (name: string) => readFileSync(new URL(`../src/ui/${name}`, import.meta.url), 'utf8');

const nothing = () => {};
function gridBar(): string {
  gridTools.set({ pictures: 'fill', setPictures: nothing });
  gridVisibility.set(server.role === 'admin' ? { shown: [{ id: 'a', name: 'Front' }], hidden: [], writable: true, set: nothing } : null);
  overviewAvailable.set(true);
  arrangeMode.set({ available: true, active: false } as never);
  const { body } = render(Frame, { props: {} });
  return body.slice(body.indexOf('<header'), body.indexOf('</header>'));
}
const gear = createRawSnippet(() => ({ render: () => '<a class="bar-tool settings-link" aria-label="Settings"></a>' }));
const cameraTools = (props: object = {}) => render(CameraTools, { props: { gear,
  shown: true, place: 'bar', boxes: { on: true, open: false, title: 'Boxes' }, performance: false, timeline: false, events: server.events ? false : null, ...props,
} }).body;

/** The bar's sizes, for a mouse. */
const css = source('WindowBar.svelte');
const px = (name: string) => Number(new RegExp(`--${name}: (\\d+)px`).exec(css)![1]);
const TOOL = px('bar-tool'), OPENER = px('bar-opener'), GAP = 8;

/** How far each tool's right edge is from the end of the bar, from the markup and the rules the two bars share. */
function places(html: string): Record<string, number> {
  const groups = html.split('class="bar-group').slice(1).filter((group) => !/^[^"]*phone-only/.test(group));
  const variable = (name: string) => Number(new RegExp(`--${name}: ?(\\d)`).exec(html)?.[1] ?? 0);
  const at: Record<string, number> = {};
  let end = 0;
  for (const group of groups.reverse()) {
    const kind = group.slice(0, group.indexOf('"'));
    if (/\bends\b/.test(kind)) end += variable('empty') * TOOL;
    const buttons = [...group.matchAll(/<(?:button|a)\b[^>]*>/g)].map(([tag]) => tag).reverse();
    for (const tag of buttons) {
      if (/"Boxes"/.test(tag)) end += variable('no-figures') * TOOL;
      if (/"Settings"/.test(tag)) end += variable('no-boxes') * (OPENER + variable('no-figures') * TOOL);
      at[/aria-label="([^"]+)"/.exec(tag)![1]!.replace(/^Show (all-cameras )?timeline$/, 'Timeline')] = end;
      end += /class="[^"]*bar-opener/.test(tag) ? OPENER : TOOL;
    }
    if (/\blast\b/.test(kind)) end += (buttons.length ? 0 : OPENER) + variable('empty') * TOOL;
    end += GAP;
  }
  return at;
}

beforeEach(() => { server.role = 'admin'; server.events = true; });

describe('the bar along the top of the window', () => {
  // The settings are on the right.
  it('has the Mac app’s parts in its order over the grid, after the web’s own logo', () => {
    const bar = gridBar();
    const order = ['data-brand-mark', '>Spywake<', 'data-grid-state="live"', '<nav', '>Cameras<', 'data-events-tab',
      'aria-label="Settings"', 'data-grid-boxes', 'data-performance-toggle', 'data-full-screen-toggle', 'data-overview-toggle', 'data-arrange-toggle', 'data-grid-visibility'];
    const at = order.map((part) => bar.indexOf(part));
    expect(at).not.toContain(-1);
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(bar).not.toContain('Keyboard shortcuts');
  });

  it('says Connecting… rather than Live while the grid’s first live pictures are on their way', () => {
    gridOpening.set(true);
    expect(gridBar()).toMatch(/class="grid-live[^"]* opening">.*?Connecting…<\/span>/s);
    gridOpening.set(false);
    expect(gridBar()).toMatch(/class="grid-live[^"]*">.*?Live<\/span>/s);
  });

  // With the timeline closed there was only Go live, so the grid could be played or stepped with the keyboard alone.
  it('has the timeline’s buttons under it at a past time while the timeline is closed, as in the apps', () => {
    const pressed: string[] = [];
    const strip = (playing: boolean, events = true) => render(GridStrip, { props: {
      playing, steps: { events, previous: false, next: true }, onplay: nothing, onstep: (way: string) => pressed.push(way), onlive: nothing,
    } }).body.replace(/<svg[\s\S]*?<\/svg>/g, '');
    const names = (html: string) => [...html.matchAll(/<button([^>]*)>([\s\S]*?)<\/button>/g)].map(([, tag, words]) => /aria-label="([^"]+)"/.exec(tag)?.[1] ?? words.replace(/<!--.*?-->/g, '').trim());
    expect(names(strip(false))).toEqual(['Previous event', 'Play', 'Next event', 'Go live']);
    expect(names(strip(true, false))).toEqual(['Previous recording', 'Pause', 'Next recording', 'Go live']);
    expect(strip(false).match(/<button[^>]* disabled/g)).toHaveLength(1);
    expect(source('GridScreen.svelte')).toMatch(/\{#if signedIn && selectedUs !== null && !overviewShown && !working\}\s*<GridStrip/);
  });

  it('has the tabs in the middle of the window, in words alone', () => {
    const rule = (selector: string) => css.slice(css.indexOf(`\n  ${selector} {`)).split('}')[0];
    expect(rule('.window-bar')).toContain('grid-template-columns: minmax(max-content, 1fr) auto minmax(max-content, 1fr);');
    expect(rule('.window-bar')).toMatch(/padding: env\(safe-area-inset-top\) max\((var\(--sw-\d\)), env\(safe-area-inset-right\)\) 0 max\(\1, env\(safe-area-inset-left\)\);/);
    expect(rule('.topbar-nav')).toContain('grid-area: 1 / 2;');
    const bar = gridBar();
    expect(bar.slice(bar.indexOf('<nav'), bar.indexOf('</nav>'))).not.toContain('<svg');
  });

  it('has tools of an icon alone, each with its name and its tooltip, and a chevron on Boxes and the eye', () => {
    for (const html of [gridBar(), cameraTools()]) {
      const tools = [...html.matchAll(/<button[^>]*class="bar-tool[^>]*>[\s\S]*?<\/button>/g)].map(([tool]) => tool);
      expect(tools.length).toBeGreaterThanOrEqual(5);
      for (const tool of tools) {
        expect(tool.replace(/<!--.*?-->|<[^>]*>/g, '').trim()).toBe('');
        expect(tool).toMatch(/aria-label="[^"]+"/);
        expect(tool).toMatch(/title="[^"]+"/);
      }
      const opens = tools.filter((tool) => tool.includes('class="opens')).map((tool) => /aria-label="([^"]+)"/.exec(tool)![1]);
      expect(opens).toEqual(html.includes('data-grid-visibility') ? ['Boxes', 'Camera visibility'] : ['Boxes']);
    }
    expect(gridBar()).toContain('title="Performance figures (I)"');
  });

  it('is one component over the grid and over a camera, which give it no sizes of their own', () => {
    for (const name of ['Frame', 'CameraTitleBar']) {
      const file = source(`${name}.svelte`);
      expect(file, name).toContain('<WindowBar');
      expect(file.slice(file.indexOf('<style>')), name).not.toMatch(/\.(brand|settings-link|tab|topbar-nav|bar-tool|side)\b[^{},]*[{,]|--bar-(tool|opener|hit|gap):/);
    }
    expect(source('CameraTools.svelte')).not.toMatch(/\.bar-tool\b|\.bar \.tool\b/);
  });

  for (const role of ['admin', 'viewer']) for (const events of [true, false]) {
    it(`keeps every tool where it is from the grid to a camera and back, for ${role === 'admin' ? 'an admin' : 'a viewer'} on a server ${events ? 'with' : 'without'} events`, () => {
      Object.assign(server, { role, events });
      const grid = places(gridBar()), shared = ['Settings', 'Boxes', 'Performance figures', 'Full screen', 'Timeline'];
      expect(Object.keys(grid)).toEqual(expect.arrayContaining(shared));
      const camera = places(cameraTools());
      for (const tool of shared) expect(camera[tool], tool).toBe(grid[tool]);
      // Also with some of them missing: while the camera loads, or with no picture to measure.
      expect(places(cameraTools({ boxes: null, performance: null, timeline: null, events: null }))['Full screen']).toBe(grid['Full screen']);
      expect(places(cameraTools({ boxes: null, performance: null })).Settings).toBe(grid.Settings);
      expect(places(cameraTools({ performance: null })).Boxes).toBe(grid.Boxes);
      if (events) expect(camera['Show events']).toBe(0);
    });
  }
});
