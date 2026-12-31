import { afterEach, describe, expect, it, vi } from 'vitest';
import { get, writable, type Readable } from 'svelte/store';
import type { Entry, Info, Viewing } from '../src/lib/sw/api';
import { MirrorData, type MirrorState } from '../src/lib/sw/mirror';
import { SessionStore, type SessionMirror } from '../src/ui/session';
import {
  becameHidden,
  DEFAULT_VIEWING_RULES,
  HIDDEN_MOTION_NOTE,
  hiddenMotionNoted,
  viewingKnown,
  viewingRules,
  viewingRulesFrom,
  type ViewingItem,
  type ViewingRules,
} from '../src/ui/viewing-rules';
import { DEFAULT_BOX_STYLE } from '../src/lib/sw/box-paint';
import { DEVICE_DEFAULTS, type DeviceSettings } from '../src/ui/device-settings';
import type { BoxSettings } from '../src/lib/sw/box-settings';

const SEED: Viewing = { not_moving: 'faint', labels: 'class', tile_boxes: 'from_320', plain_motion: 'faint', plain_motion_tiles: 'off' };
const item = (value: Partial<Viewing>, version = 2): ViewingItem => ({ version, value: { ...SEED, ...value } });
/** The rules with the box rules at their defaults, as the seed has them. */
const rules = (plainMotion: ViewingRules['plainMotion'], plainMotionTiles: boolean): ViewingRules => ({ plainMotion, plainMotionTiles, boxes: DEFAULT_BOX_STYLE });

describe('the rules from the server’s Viewing', () => {
  it('are faint until the item has arrived, then the item’s', () => {
    expect(viewingRulesFrom(null)).toEqual(rules('faint', false));
    for (const plainMotion of ['faint', 'listed', 'hidden'] as const) {
      expect(viewingRulesFrom(item({ plain_motion: plainMotion })).plainMotion).toBe(plainMotion);
    }
    expect(viewingRulesFrom(item({ plain_motion: 'listed', plain_motion_tiles: 'on' }))).toEqual(rules('listed', true));
  });

  it('light no tile while plain motion is hidden, which shows nothing at all', () => {
    expect(viewingRulesFrom(item({ plain_motion: 'hidden', plain_motion_tiles: 'on' }))).toEqual(rules('hidden', false));
    expect(viewingRulesFrom(item({ plain_motion: 'faint', plain_motion_tiles: 'on' })).plainMotionTiles).toBe(true);
  });

  it('read an item stored before plain_motion_tiles as off, and a value this client does not know as faint', () => {
    const { plain_motion_tiles: _tiles, ...older } = SEED;
    expect(viewingRulesFrom({ version: 1, value: { ...older, plain_motion: 'listed' } })).toEqual(rules('listed', false));
    expect(viewingRulesFrom(item({ plain_motion: 'loud' as Viewing['plain_motion'] })).plainMotion).toBe('faint');
  });

  it('are known once /info is read and the item has arrived', () => {
    const info = { capabilities: ['viewing.v1'] } as Info;
    expect(viewingKnown(null, null)).toBe(false);
    expect(viewingKnown(null, item({}))).toBe(false);
    expect(viewingKnown(info, null)).toBe(false);
    expect(viewingKnown(info, item({ plain_motion: 'hidden' }))).toBe(true);
  });

  it('say plain motion became Hidden only between known settings, so a link opened on a Hidden server stays open', () => {
    expect(becameHidden(null, 'hidden')).toBe(false);
    expect(becameHidden('listed', 'hidden')).toBe(true);
    expect(becameHidden('faint', 'hidden')).toBe(true);
    expect(becameHidden('hidden', 'hidden')).toBe(false);
    expect(becameHidden('hidden', 'listed')).toBe(false);
    expect(HIDDEN_MOTION_NOTE).toBe('Plain motion is hidden on this server, so this event isn’t listed.');
    // Every player and page that shows a plain motion incident under Hidden says so, a Disabled
    // camera's snapshot included; never for an object incident, nor under another setting.
    expect(hiddenMotionNoted({ kind: 'motion' }, 'hidden')).toBe(true);
    expect(hiddenMotionNoted({ kind: 'object' }, 'hidden')).toBe(false);
    expect(hiddenMotionNoted({ kind: 'motion' }, 'faint')).toBe(false);
    expect(hiddenMotionNoted({ kind: 'motion' }, 'listed')).toBe(false);
    expect(hiddenMotionNoted(null, 'hidden')).toBe(false);
  });

  it('as a store, change at once with the item, and say nothing when the rules stay the same', () => {
    const viewing = writable<ViewingItem | null>(null);
    const heard: ViewingRules[] = [];
    const stop = viewingRules(viewing).subscribe((rules) => heard.push(rules));
    viewing.set(item({ plain_motion: 'listed' }));
    // A new version saying the same (not_moving is a rule of its own: its change is heard, in the box rules' tests).
    viewing.set(item({ plain_motion: 'listed' }, 3));
    viewing.set(item({ plain_motion: 'hidden' }, 4));
    viewing.set(null);
    expect(heard.map((rules) => rules.plainMotion)).toEqual(['faint', 'listed', 'hidden', 'faint']);
    stop();
  });
});

describe('the box rules', () => {
  it('come from the server’s Viewing', () => {
    expect(viewingRulesFrom(item({})).boxes).toEqual({ still: 'faint', stillLabels: 'off', label: 'class', tiles: 'from-320' });
    expect(viewingRulesFrom(item({ not_moving: 'shown', labels: 'class_confidence', tile_boxes: 'never' })).boxes)
      .toEqual({ still: 'shown', stillLabels: 'off', label: 'confidence', tiles: 'never' });
    expect(viewingRulesFrom(item({ not_moving_labels: 'on' })).boxes.stillLabels).toBe('on');
    expect(viewingRulesFrom(item({ not_moving: 'hidden' })).boxes.still).toBe('hidden');
  });

  it('read a value this client does not know as its default', () => {
    const odd = item({ not_moving: 'dim' as Viewing['not_moving'], labels: 'words' as Viewing['labels'], tile_boxes: 'from_480' as Viewing['tile_boxes'] });
    expect(viewingRulesFrom(odd).boxes).toEqual(DEFAULT_BOX_STYLE);
  });
});

describe('the session gives the rules from its mirror', () => {
  const origin = 'https://127.0.0.1:8443';
  const session = { kind: 'device', principal_id: 'device-1', user_id: 'user-1', role: 'admin', grants: [] };
  const infoWith = (capabilities: string[]) => ({ id: 'installation', versions: ['v0'], capabilities, timezone: 'Etc/UTC', now_us: 1, build: 'test', classes: [] });
  const EMPTY: MirrorState = { cursor: null, kinds: new Map(), phase: 'snapshot', resets: 0, detail: '' };
  const viewingEntry = (value: Partial<Viewing>, version = 1): Entry => ({ id: 'installation', version, resource: { kind: 'viewing', data: { ...SEED, ...value } } });
  const published = (entries: readonly Entry[], generation = 'g'): MirrorState => {
    const data = new MirrorData();
    data.replace({ generation, after: 1 }, entries);
    return { ...data.state, phase: 'connected' };
  };

  function signIn(capabilities: string[], device?: Readable<DeviceSettings>, boxSettings?: (settings: BoxSettings) => void) {
    const state = writable<MirrorState>(EMPTY);
    let signedOut = () => {};
    const mirror = (_client: unknown, gone: () => void): SessionMirror => {
      signedOut = gone;
      return { start() {}, stop() { state.set({ ...EMPTY, phase: 'signed-out' }); }, state };
    };
    const routes: Record<string, unknown> = { '/session': session, '/info': infoWith(capabilities), '/pairings/redeem': {} };
    const send = vi.fn<typeof fetch>(async (input) => {
      const path = new URL(String(input)).pathname.replace(/^\/v0/, '');
      return path in routes ? Response.json(routes[path]) : Response.json({ code: 'not_found', message: 'Not found' }, { status: 404 });
    });
    const store = new SessionStore({
      origin, send, deviceName: () => 'Test', mirror, device, boxSettings,
      media: new EventTarget(), visibility: Object.assign(new EventTarget(), { visibilityState: 'visible' }),
    });
    return { store, state, routes, signOut: () => signedOut() };
  }

  afterEach(() => { vi.restoreAllMocks(); });

  it('follows /viewing in the mirror: faint until it arrives, then each change at once', async () => {
    const { store, state } = signIn(['analysis.v1', 'viewing.v1']);
    const heard: string[] = [];
    const stop = store.viewingRules.subscribe((rules) => heard.push(`${rules.plainMotion}/${rules.plainMotionTiles}`));
    await store.start();
    expect(get(store.viewing)).toBeNull();
    state.set(published([viewingEntry({ plain_motion: 'listed' })]));
    expect(get(store.viewing)?.version).toBe(1);
    state.set(published([viewingEntry({ plain_motion: 'listed', plain_motion_tiles: 'on' }, 2)]));
    state.set(published([viewingEntry({ plain_motion: 'hidden', plain_motion_tiles: 'on' }, 3)]));
    expect(heard).toEqual(['faint/false', 'listed/false', 'listed/true', 'hidden/false']);
    stop();
    store.dispose();
  });

  // The rules belong to this server and this sign-in.
  it.each([
    ['another installation at the same address', { id: 'installation-b' }],
    ['the same installation', {}],
  ] as const)('a new sign-in to %s never sees the last one’s Viewing: the defaults rule until its own item arrives', async (_, changed) => {
    const { store, state, routes, signOut } = signIn(['analysis.v1', 'viewing.v1']);
    await store.start();
    state.set(published([viewingEntry({ not_moving: 'hidden' }, 1)]));
    expect(get(store.viewingRules).boxes.still).toBe('hidden');
    signOut();
    routes['/info'] = { ...infoWith(['analysis.v1', 'viewing.v1']), ...changed };
    const heard: string[] = [];
    const stop = store.viewingRules.subscribe((next) => { if (store.current.phase === 'signed-in') heard.push(next.boxes.still); });
    let itemWhenSignedIn: unknown = 'not yet';
    const unsubscribe = store.subscribe((next) => { if (next.phase === 'signed-in') itemWhenSignedIn = get(store.viewing); });
    expect(await store.signIn('a-new-code')).toEqual({ ok: true });
    // Held before its first snapshot: the defaults, not the last sign-in's Hidden.
    expect(itemWhenSignedIn).toBeNull();
    expect(get(store.viewing)).toBeNull();
    expect(get(store.viewingRules).boxes.still).toBe('faint');
    state.set(published([viewingEntry({ not_moving: 'shown' }, 1)], 'g2'));
    expect(get(store.viewingRules).boxes.still).toBe('shown');
    expect(heard).not.toContain('hidden');
    stop();
    unsubscribe();
    store.dispose();
  });

  it('a reset that throws the mirror’s entries away drops the Viewing item: the defaults rule until the new snapshot', async () => {
    const { store, state } = signIn(['analysis.v1', 'viewing.v1']);
    await store.start();
    state.set(published([viewingEntry({ not_moving: 'hidden' }, 1)]));
    expect(get(store.viewingRules).boxes).toEqual({ still: 'hidden', stillLabels: 'off', label: 'class', tiles: 'from-320' });
    state.set({ ...EMPTY, resets: 1, discards: 1, detail: 'permissions_changed' });
    expect(get(store.viewing)).toBeNull();
    expect(get(store.viewingRules).boxes).toEqual(DEFAULT_BOX_STYLE);
    state.set({ ...published([viewingEntry({ not_moving: 'shown' }, 2)], 'g2'), resets: 1, discards: 1 });
    expect(get(store.viewingRules).boxes.still).toBe('shown');
    store.dispose();
  });

  it('sends the box settings to the media worker while signed in, and stops on sign-out', async () => {
    const device = writable<DeviceSettings>(DEVICE_DEFAULTS);
    const sent: string[] = [];
    const { store, state, signOut } = signIn(['analysis.v1', 'viewing.v1'], device, (settings) => sent.push(`${settings.on}/${settings.style.still}/${settings.style.stillLabels}`));
    expect(sent).toEqual([]);
    await store.start();
    expect(sent).toEqual(['true/faint/off']);
    state.set(published([viewingEntry({ not_moving: 'hidden' }, 1)]));
    state.set(published([viewingEntry({ not_moving: 'hidden', not_moving_labels: 'on' }, 2)]));
    device.set({ ...DEVICE_DEFAULTS, boxes: false });
    expect(sent).toEqual(['true/faint/off', 'true/hidden/off', 'true/hidden/on', 'false/hidden/on']);
    signOut();
    device.set({ ...DEVICE_DEFAULTS, boxes: true });
    // Nothing after sign-out: the subscription went with the sign-in.
    expect(sent).toHaveLength(4);
    expect(await store.signIn('a-new-code')).toEqual({ ok: true });
    expect(sent.slice(4)).toEqual(['true/faint/off']);
    store.dispose();
    device.set({ ...DEVICE_DEFAULTS, boxes: false });
    expect(sent).toHaveLength(5);
  });
});
