import { describe, expect, it, vi } from 'vitest';
import { writable } from 'svelte/store';
import { DEFAULT_BOX_STYLE } from '../src/lib/sw/box-paint';
import { DEFAULT_BOX_SETTINGS } from '../src/lib/sw/box-settings';
import { boxesChip, boxSettingsOf, followBoxSettings, holdWords, type ChipInput } from '../src/ui/boxes';
import { DEVICE_DEFAULTS, DeviceSettingsStore, DEVICE_SETTINGS_PREFIX } from '../src/ui/device-settings';

const base: ChipInput = {
  boxes: true, paused: false, failed: false, unaligned: false, live: true, playing: true, speedQuarters: 4, behindUs: null,
};

describe('the box settings the media worker is given', () => {
  it('are the defaults for a new device', () => {
    expect(boxSettingsOf(DEVICE_DEFAULTS, DEFAULT_BOX_STYLE)).toEqual(DEFAULT_BOX_SETTINGS);
  });

  it('carry every box setting of this device, drawn by the rules given', () => {
    expect(boxSettingsOf({ ...DEVICE_DEFAULTS, boxes: false, liveHold: 'soonest', boxesPeople: false }, { still: 'shown', stillLabels: 'off', label: 'confidence', tiles: 'never' }))
      .toEqual({
        on: false, classes: { person: false, vehicle: true, animal: true, other: true }, live: 'soonest',
        style: { still: 'shown', stillLabels: 'off', label: 'confidence', tiles: 'never' },
      });
  });

  it('are sent whole when the rules change, as when a device setting does, and not when neither moves', () => {
    const store = new DeviceSettingsStore(() => ({ getItem: () => null, setItem: () => {} }));
    const rules = writable({ boxes: DEFAULT_BOX_STYLE });
    const send = vi.fn();
    const stop = followBoxSettings(store, rules, send);
    expect(send).toHaveBeenCalledTimes(1);
    rules.set({ boxes: { ...DEFAULT_BOX_STYLE, still: 'hidden' } });
    expect(send).toHaveBeenCalledTimes(2);
    expect(send).toHaveBeenLastCalledWith({ ...DEFAULT_BOX_SETTINGS, style: { still: 'hidden', stillLabels: 'off', label: 'class', tiles: 'from-320' } });
    rules.set({ boxes: { ...DEFAULT_BOX_STYLE, still: 'hidden' } });
    expect(send).toHaveBeenCalledTimes(2);
    store.set('liveHold', 'soonest');
    expect(send).toHaveBeenCalledTimes(3);
    expect(send.mock.lastCall?.[0]).toMatchObject({ live: 'soonest', style: { still: 'hidden' } });
    stop();
    rules.set({ boxes: DEFAULT_BOX_STYLE });
    expect(send).toHaveBeenCalledTimes(3);
  });

  it('are sent at once and again only when a box setting changes', () => {
    const store = new DeviceSettingsStore(() => ({ getItem: () => null, setItem: () => {} }));
    const send = vi.fn();
    const stop = followBoxSettings(store, writable({ boxes: DEFAULT_BOX_STYLE }), send);
    expect(send).toHaveBeenCalledTimes(1);
    expect(send).toHaveBeenLastCalledWith(DEFAULT_BOX_SETTINGS);
    store.set('tileActivity', false);
    expect(send).toHaveBeenCalledTimes(1);
    store.set('boxes', false);
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.lastCall?.[0].on).toBe(false);
    stop();
    store.set('boxes', true);
    expect(send).toHaveBeenCalledTimes(2);
    expect(DEVICE_SETTINGS_PREFIX).toBe('sw.device.');
  });
});

describe('the chip beside the clock', () => {
  it('says nothing when all is well, or with boxes off', () => {
    expect(boxesChip(base)).toBeNull();
    expect(boxesChip({ ...base, boxes: false, paused: true, unaligned: true, behindUs: 500_000 })).toBeNull();
  });

  it('says detection is paused, first of all', () => {
    expect(boxesChip({ ...base, paused: true, unaligned: true, behindUs: 500_000 })).toMatchObject({ kind: 'paused', text: 'Detection paused' });
  });

  it('says boxes are unavailable on a stream they cannot be lined up with', () => {
    expect(boxesChip({ ...base, unaligned: true, behindUs: 500_000 })).toEqual({
      kind: 'unavailable', text: 'Boxes unavailable', title: 'The server cannot line up boxes with this stream',
    });
  });

  it('says there are no boxes at 8× and faster, only while recorded footage plays', () => {
    expect(boxesChip({ ...base, live: false, speedQuarters: 32 })).toMatchObject({ kind: 'fast', text: 'No boxes at 8×' });
    expect(boxesChip({ ...base, live: false, speedQuarters: 64 })).toMatchObject({ text: 'No boxes at 16×' });
    expect(boxesChip({ ...base, live: false, speedQuarters: 16 })).toBeNull();
    expect(boxesChip({ ...base, live: false, playing: false, speedQuarters: 32 })).toBeNull();
    expect(boxesChip({ ...base, live: true, speedQuarters: 32 })).toBeNull();
  });

  it('says nothing when the camera’s analysis has failed, not even at 8×', () => {
    expect(boxesChip({ ...base, failed: true, live: false, speedQuarters: 32 })).toBeNull();
    expect(boxesChip({ ...base, failed: true, unaligned: true, behindUs: 500_000 })).toBeNull();
  });

  it('says how far behind boxes are, live only, rounded up to a tenth of a second', () => {
    expect(boxesChip({ ...base, behindUs: 450_000 })).toMatchObject({ kind: 'behind', text: 'Boxes behind · 0.5 s' });
    expect(boxesChip({ ...base, behindUs: 1_210_000 })).toMatchObject({ text: 'Boxes behind · 1.3 s' });
    expect(boxesChip({ ...base, live: false, behindUs: 450_000 })).toBeNull();
  });
});

describe('what the hold costs, in the menu', () => {
  it('names the hold the boxes need, at most 0.4 s, or nothing when there is none', () => {
    expect(holdWords(220_000)).toBe('Live is held 0.22 s so boxes sit on the picture');
    expect(holdWords(600_000)).toBe('Live is held 0.4 s so boxes sit on the picture');
    expect(holdWords(0)).toBe('Live is held about 0.2 s so boxes sit on the picture');
    expect(holdWords(null)).toBe('Live is held about 0.2 s so boxes sit on the picture');
  });

  it('names the hold the view can carry, not the uncapped need', () => {
    // A 4K30 view keeping one picture in 128 MiB carries about 0.2 s.
    expect(holdWords(600_000, 200_000)).toBe('Live is held 0.2 s so boxes sit on the picture');
    expect(holdWords(150_000, 200_000)).toBe('Live is held 0.15 s so boxes sit on the picture');
    expect(holdWords(600_000, 400_000)).toBe('Live is held 0.4 s so boxes sit on the picture');
  });
});
