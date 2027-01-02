import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Grant, StreamHealth } from '../src/lib/sw/api';
import { NO_MICROPHONE, soundMode, soundTrouble, withoutMicrophone } from '../src/ui/settings/sound';
import { hearingAllowed, NOT_RECORDED, soundButton } from '../src/ui/camera-sound';
import { DEVICE_DEFAULTS } from '../src/ui/device-settings';
import { allowedNames, putUserBody, rightsWords, setRight } from '../src/ui/settings/people';

const streams = (sound?: StreamHealth['sound']) => ({ main: { sound }, sub: {} }) as unknown as Parameters<typeof soundButton>[0]['streams'];
const here = { capability: true, sound: 'live', allowed: true, live: true, on: false, streams: streams({ state: 'ok', offered: 'AAC' }), profile: 'main' as const, decoder: true, safari: false };

describe('the speaker button', () => {
  it('is there only where the camera’s sound is on, this person may hear it and the server can', () => {
    expect(soundButton(here)).toEqual({ on: false, why: null });
    expect(soundButton({ ...here, on: true })).toEqual({ on: true, why: null });
    for (const no of [{ sound: undefined }, { sound: 'off' }, { allowed: false }, { capability: false }]) expect(soundButton({ ...here, ...no }), JSON.stringify(no)).toBeNull();
  });

  it('is not there at all for a camera without sound to play, and keeps its place until that is known', () => {
    const button = (sound: StreamHealth['sound'], change: Partial<typeof here> = {}) => soundButton({ ...here, streams: streams(sound), ...change });
    for (const state of ['none', 'refused', 'unsupported', 'off', 'something new']) {
      expect(button({ state }), state).toBeNull();
      expect(button({ state }, { live: false }), state).toBeNull();
      expect(button({ state }, { on: true }), state).toBeNull();
    }
    for (const live of [true, false]) {
      expect(button({ state: 'unknown' }, { live })).toBe('room');
      expect(button(undefined, { live })).toBe('room');
    }
    // Heard already, a server that starts again doesn't turn it off.
    expect(button({ state: 'unknown' }, { on: true })).toEqual({ on: true, why: null });
    // No room is kept where there can't be a button.
    for (const no of [{ sound: 'off' }, { allowed: false }, { capability: false }]) expect(button(undefined, no)).toBeNull();
  });

  it('is grey with a reason where it can’t be heard here or now', () => {
    const why = (change: Partial<typeof here>) => { const button = soundButton({ ...here, on: true, ...change }); return button === 'room' ? null : button; };
    expect(why({ live: false })).toEqual({ on: false, why: NOT_RECORDED });
    expect(why({ decoder: false, safari: true })?.why).toBe('Update Safari to hear sound');
    expect(why({ decoder: false, streams: streams({ state: 'ok', offered: 'G.711' }) })).toEqual({ on: true, why: null });
    expect(why({ streams: streams({ state: 'waiting' }) })).toEqual({ on: true, why: null });
  });
});

describe('the microphone on a camera’s page', () => {
  it('is on until somebody turned it off', () => {
    expect([undefined, 'live', 'off'].map(soundMode)).toEqual(['live', 'live', 'off']);
  });

  it('is nothing to choose for a camera without one, and says why a camera with one is silent', () => {
    const of = (main?: string, sub?: string) => withoutMicrophone({ main: { sound: main ? { state: main } : undefined }, sub: { sound: sub ? { state: sub } : undefined } } as Parameters<typeof withoutMicrophone>[0]);
    expect([of('none', 'none'), of('none'), of('none', 'unknown')]).toEqual([true, true, true]);
    expect([of(), of('unknown', 'unknown'), of('ok', 'none'), of('refused', 'refused'), of('off', 'off')]).toEqual([false, false, false, false, false]);
    expect(NO_MICROPHONE).toMatch(/no microphone/);
    expect(soundTrouble({ state: 'ok', offered: 'AAC' })).toBeNull();
    expect(soundTrouble({ state: 'refused', offered: 'AAC' })).toMatch(/isn’t giving its sound/);
    expect(soundTrouble({ state: 'unsupported', offered: 'G.726' })).toMatch(/format Spywake can’t play \(G\.726\)/);
  });
});

describe('who may hear', () => {
  const grant = (sound?: boolean): Grant => ({ camera_id: 'a', live: true, playback: true, ...(sound !== undefined && { sound }) });
  it('takes a permission of its own, but for an admin', () => {
    expect(hearingAllowed({ role: 'viewer', grants: [grant()] }, 'a')).toBe(false);
    expect(hearingAllowed({ role: 'viewer', grants: [grant(true)] }, 'a')).toBe(true);
    expect(hearingAllowed({ role: 'viewer', grants: [grant(true)] }, 'b')).toBe(false);
    expect(hearingAllowed({ role: 'viewer', grants: [grant(true)] }, 'a', false)).toBe(false);
    expect(hearingAllowed({ role: 'admin', grants: [] }, 'a')).toBe(true);
  });

  it('is kept when another right changes, and goes with the last thing to see', () => {
    const user = { name: 'Sam', role: 'viewer' as const, grants: [grant(true)] } as unknown as Parameters<typeof setRight>[0];
    const live = setRight(user, 'a', 'playback', false);
    expect(putUserBody(live).grants).toEqual([{ camera_id: 'a', live: true, playback: false, sound: true }]);
    expect(putUserBody(setRight(live, 'a', 'sound', false)).grants).toEqual([{ camera_id: 'a', live: true, playback: false }]);
    expect(setRight(live, 'a', 'live', false).grants).toEqual([]);
    expect(rightsWords({ live: true, playback: true, sound: true, talk: false })).toBe('live, recordings and sound');
    expect(allowedNames(null, 'a', 'sound')).toBe('Admins only');
  });
});

describe('hearing', () => {
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); vi.resetModules(); });

  /** The browser's sound, faked: what is running, and what was closed. */
  async function speaker() {
    vi.useFakeTimers();
    vi.stubGlobal('window', {});
    vi.stubGlobal('navigator', {});
    vi.doMock('../src/lib/sw/sound-worklet.ts?worker&url', () => ({ default: '/assets/worklet.js' }));
    const { Hearing } = await import('../src/lib/sw/hearing');
    const levels: number[] = [];
    const contexts: { state: string; close: ReturnType<typeof vi.fn>; onstatechange: (() => void) | null }[] = [];
    const hearing = new Hearing({
      context: () => {
        const context = {
          state: 'running', currentTime: 0, destination: {}, onstatechange: null, audioWorklet: { addModule: () => Promise.resolve() },
          getOutputTimestamp: () => ({ contextTime: 0, performanceTime: 1 }), resume: () => Promise.resolve(), close: vi.fn(() => Promise.resolve()),
          createGain: () => ({ gain: { value: 1, setTargetAtTime: (level: number) => { levels.push(level); } }, connect: vi.fn() }),
        };
        contexts.push(context);
        return context as never;
      },
      node: () => ({ connect: vi.fn(), port: { postMessage: vi.fn() } }) as never,
    });
    return { hearing, contexts, levels };
  }
  const view = () => ({ listen: vi.fn() });

  it('hears one camera at a time, and gives the speaker back', async () => {
    const { hearing, contexts } = await speaker();
    const a = view(), b = view(), ended = vi.fn();
    expect(hearing.view).toBeNull();
    await hearing.start(a, ended);
    expect(a.listen).toHaveBeenCalledOnce();
    await hearing.start(b, vi.fn());
    expect(ended.mock.calls).toEqual([['other']]);
    expect(a.listen).toHaveBeenLastCalledWith(null);
    expect(hearing.view).toBe(b);
    hearing.stop(a);
    expect(hearing.view).toBe(b);
    hearing.stop(b);
    expect(hearing.view).toBeNull();
    vi.advanceTimersByTime(100);
    expect(contexts.every(({ close }) => close.mock.calls.length === 1)).toBe(true);
  });

  it('goes off when the system takes the speaker, and doesn’t come back by itself', async () => {
    const { hearing, contexts } = await speaker();
    const a = view(), ended = vi.fn();
    await hearing.start(a, ended);
    contexts[0].state = 'interrupted';
    contexts[0].onstatechange?.();
    expect(ended.mock.calls).toEqual([['interrupted']]);
    expect(a.listen).toHaveBeenLastCalledWith(null);
    expect(hearing.view).toBeNull();
  });

  it('is muted while the person talks, whatever the slider does, and is as loud as before afterwards', async () => {
    const { hearing, levels } = await speaker();
    hearing.volume(0.5);
    await hearing.start(view(), vi.fn());
    hearing.hush(true);
    hearing.volume(1);
    expect(levels).toEqual([0, 0]);
    hearing.hush(false);
    expect(levels.at(-1)).toBe(1);
    expect(hearing.view).not.toBeNull();
  });

  it('is never kept on this device, only how loud, and whether clips are saved with it', () => {
    expect(Object.keys(DEVICE_DEFAULTS).filter((key) => /sound|hear/i.test(key)).sort()).toEqual(['saveSound', 'soundVolume']);
  });
});
