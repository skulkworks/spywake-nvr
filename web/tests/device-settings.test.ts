import { describe, expect, it, vi } from 'vitest';
import {
  DEVICE_DEFAULTS,
  DeviceSettingsStore,
  OLD_DEVICE_SETTINGS_KEY,
  type DeviceSettings,
} from '../src/ui/device-settings';

/** Storage in memory; `initial`, if given, as the old single record. */
function memory(initial?: string) {
  const store = new Map<string, string>(initial === undefined ? [] : [[OLD_DEVICE_SETTINGS_KEY, initial]]);
  return {
    store,
    getItem: vi.fn((key: string) => store.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => { store.set(key, value); }),
  };
}

function events() {
  const listeners = new Set<(event: { key: string | null }) => void>();
  return {
    listeners,
    addEventListener: vi.fn((_: 'storage', listener: (event: { key: string | null }) => void) => { listeners.add(listener); }),
    removeEventListener: vi.fn((_: 'storage', listener: (event: { key: string | null }) => void) => { listeners.delete(listener); }),
    fire(key: string | null) { for (const listener of [...listeners]) listener({ key }); },
  };
}

/** The settings a page reads from the old single record's text. */
function parsed(text?: string) {
  const storage = memory(text);
  return new DeviceSettingsStore(() => storage).current;
}

describe('parsing the stored settings', () => {
  it('gives the defaults for a new device: tile activity on, boxes on for every class, live held, camera text on', () => {
    expect(DEVICE_DEFAULTS).toEqual({
      tileActivity: true, boxes: true, boxesPeople: true, boxesVehicles: true, boxesAnimals: true, boxesOther: true,
      liveHold: 'exact', snapshotBoxes: false,
      showCameraText: true, snapshotCameraText: true, cameraFit: 'fill', eventsClasses: [], eventsCameras: [], soundVolume: 1, saveSound: true,
    });
    expect(parsed()).toEqual(DEVICE_DEFAULTS);
  });

  it.each([
    ['not JSON', '{tileActivity: false'],
    ['JSON that is not an object', '[false]'],
    ['null', 'null'],
    ['a number', '0'],
    ['a string where a boolean goes', '{"v":1,"tileActivity":"false"}'],
    ['a number where a boolean goes', '{"v":1,"tileActivity":0}'],
    ['null where a boolean goes', '{"v":1,"tileActivity":null}'],
    ['nothing for the field', '{"v":1}'],
  ])('reads %s as the default', (_, text) => {
    expect(parsed(text)).toEqual(DEVICE_DEFAULTS);
  });

  it('reads a good field whatever the version or the fields it does not know', () => {
    expect(parsed('{"v":1,"tileActivity":false}')).toEqual({ ...DEVICE_DEFAULTS, tileActivity: false });
    expect(parsed('{"v":7,"tileActivity":false,"later":{"on":true}}')).toEqual({ ...DEVICE_DEFAULTS, tileActivity: false });
  });
});

describe('the box settings', () => {
  it.each([
    ['boxes', false],
    ['boxesPeople', false],
    ['boxesVehicles', false],
    ['boxesAnimals', false],
    ['boxesOther', false],
    ['liveHold', 'soonest'],
    ['snapshotBoxes', true],
  ] as const)('round trips %s = %s through storage', (key, value) => {
    const storage = memory();
    const settings = new DeviceSettingsStore(() => storage);
    settings.set(key, value as never);
    expect(JSON.parse(storage.store.get(`sw.device.${key}`)!)).toEqual(value);
    expect(new DeviceSettingsStore(() => storage).current).toEqual({ ...DEVICE_DEFAULTS, [key]: value });
  });

  it.each([
    ['boxes', '"no"'],
    ['boxesPeople', '1'],
    ['liveHold', '"later"'],
    ['snapshotBoxes', 'null'],
  ])('reads a bad %s (%s) as its default, and keeps the other fields', (key, value) => {
    expect(parsed(`{"v":1,"${key}":${value},"tileActivity":false}`)).toEqual({ ...DEVICE_DEFAULTS, tileActivity: false });
  });

  it('refuses a value that is not one of the choices', () => {
    const storage = memory();
    const settings = new DeviceSettingsStore(() => storage);
    settings.set('cameraFit', 'dim' as never);
    settings.set('liveHold', true as never);
    expect(settings.current).toEqual(DEVICE_DEFAULTS);
    expect(storage.setItem).not.toHaveBeenCalled();
  });
});

describe('camera text on the picture', () => {
  it.each([true, false])('keeps the choice a device has already saved (%s)', (saved) => {
    const storage = memory();
    storage.store.set('sw.device.showCameraText', JSON.stringify(saved));
    expect(new DeviceSettingsStore(() => storage).current.showCameraText).toBe(saved);
  });
});

describe('how a single camera fits its space', () => {
  it('is Fill until Whole is chosen, remembered for every camera of this device apart from the grid’s', () => {
    expect(DEVICE_DEFAULTS.cameraFit).toBe('fill');
    const storage = memory();
    new DeviceSettingsStore(() => storage).set('cameraFit', 'whole');
    expect([...storage.store.keys()]).toEqual(['sw.device.cameraFit']);
    expect(new DeviceSettingsStore(() => storage).current.cameraFit).toBe('whole');
  });
});

describe('the Events screen’s filters', () => {
  it('start empty and are kept as lists under their own keys', () => {
    expect(DEVICE_DEFAULTS.eventsClasses).toEqual([]);
    expect(DEVICE_DEFAULTS.eventsCameras).toEqual([]);
    const storage = memory();
    const settings = new DeviceSettingsStore(() => storage);
    settings.set('eventsClasses', ['animal', 'person']);
    settings.set('eventsCameras', ['cam-1']);
    expect([...storage.store.keys()].sort()).toEqual(['sw.device.eventsCameras', 'sw.device.eventsClasses']);
    expect(storage.store.get('sw.device.eventsClasses')).toBe('["animal","person"]');
    const later = new DeviceSettingsStore(() => storage).current;
    expect(later.eventsClasses).toEqual(['animal', 'person']);
    expect(later.eventsCameras).toEqual(['cam-1']);
  });

  it('read as empty when what is stored is not a list of text, and refuse a change that is not one', () => {
    const storage = memory();
    storage.setItem('sw.device.eventsClasses', '"person"');
    storage.setItem('sw.device.eventsCameras', '[1,2]');
    const settings = new DeviceSettingsStore(() => storage);
    expect(settings.current.eventsClasses).toEqual([]);
    expect(settings.current.eventsCameras).toEqual([]);
    settings.set('eventsCameras', [1] as never);
    expect(settings.current.eventsCameras).toEqual([]);
  });

  it('tell subscribers of a changed list, and not of the same list again', () => {
    const settings = new DeviceSettingsStore(() => memory());
    const seen: (readonly string[])[] = [];
    settings.subscribe((value) => seen.push(value.eventsClasses));
    settings.set('eventsClasses', ['person']);
    settings.set('eventsClasses', ['person']);
    settings.set('eventsClasses', []);
    expect(seen).toEqual([[], ['person'], []]);
  });
});

describe('the store', () => {
  it('round trips a change through storage', () => {
    const storage = memory();
    const first = new DeviceSettingsStore(() => storage);
    expect(first.current.tileActivity).toBe(true);
    first.set('tileActivity', false);
    expect(first.current.tileActivity).toBe(false);
    expect(storage.store.get('sw.device.tileActivity')).toBe('false');
    // A new page reads what the last one wrote.
    expect(new DeviceSettingsStore(() => storage).current).toEqual({ ...DEVICE_DEFAULTS, tileActivity: false });
  });

  it('keeps a change whose write failed for the visit, and writes it with the next change', () => {
    let fail = true;
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => { if (fail) throw new Error('full'); store.set(key, value); },
    };
    const settings = new DeviceSettingsStore(() => storage);
    settings.set('tileActivity', false);
    expect(settings.current.tileActivity).toBe(false);
    expect(store.size).toBe(0);
    // Another tab writes the setting; this page's unsaved change still stands over it.
    store.set('sw.device.tileActivity', 'true');
    settings.reload();
    expect(settings.current.tileActivity).toBe(false);
    // The next change writes it too.
    fail = false;
    settings.set('boxes', false);
    expect(store.get('sw.device.tileActivity')).toBe('false');
    expect(store.get('sw.device.boxes')).toBe('false');
  });

  it('reads storage once, then keeps its own value', () => {
    const storage = memory();
    storage.store.set('sw.device.tileActivity', 'false');
    const settings = new DeviceSettingsStore(() => storage);
    expect(settings.current.tileActivity).toBe(false);
    const reads = storage.getItem.mock.calls.length;
    expect(settings.current.tileActivity).toBe(false);
    expect(storage.getItem).toHaveBeenCalledTimes(reads);
  });

  it.each(['"no"', 'not JSON', 'null'])('reads a bad stored value (%s) as the default, and writes a good one over it', (text) => {
    const storage = memory();
    storage.store.set('sw.device.tileActivity', text);
    const settings = new DeviceSettingsStore(() => storage);
    expect(settings.current).toEqual(DEVICE_DEFAULTS);
    settings.set('tileActivity', false);
    expect(storage.store.get('sw.device.tileActivity')).toBe('false');
  });

  it('refuses a value of the wrong type', () => {
    const storage = memory();
    const settings = new DeviceSettingsStore(() => storage);
    settings.set('tileActivity', 'off' as unknown as boolean);
    expect(settings.current).toEqual(DEVICE_DEFAULTS);
    expect(storage.setItem).not.toHaveBeenCalled();
  });

  it('works for the visit when storage throws, and says nothing', () => {
    const throwing = {
      getItem: () => { throw new Error('blocked'); },
      setItem: () => { throw new Error('blocked'); },
    };
    const settings = new DeviceSettingsStore(() => throwing);
    expect(settings.current).toEqual(DEVICE_DEFAULTS);
    settings.set('tileActivity', false);
    expect(settings.current.tileActivity).toBe(false);
    expect(new DeviceSettingsStore(() => undefined).current).toEqual(DEVICE_DEFAULTS);
  });

  it('tells subscribers at once and on a change, never for a change to the same value', () => {
    const settings = new DeviceSettingsStore(() => memory());
    const seen: DeviceSettings[] = [];
    const stop = settings.subscribe((value) => seen.push(value));
    settings.set('tileActivity', true);
    settings.set('tileActivity', false);
    stop();
    settings.set('tileActivity', true);
    expect(seen).toEqual([DEVICE_DEFAULTS, { ...DEVICE_DEFAULTS, tileActivity: false }]);
  });

  it("reads another tab's write, with or without subscribers, listening once for the page's life", () => {
    const storage = memory();
    const window = events();
    const settings = new DeviceSettingsStore(() => storage, window);
    const seen: boolean[] = [];
    const a = settings.subscribe((value) => seen.push(value.tileActivity));
    const b = settings.subscribe(() => {});
    expect(window.addEventListener).toHaveBeenCalledTimes(1);
    storage.store.set('sw.device.tileActivity', 'false');
    window.fire('sw.grid.readout');
    expect(seen).toEqual([true]);
    window.fire('sw.device.tileActivity');
    expect(seen).toEqual([true, false]);
    // Site data cleared in another tab: back to the defaults.
    storage.store.clear();
    window.fire(null);
    expect(seen).toEqual([true, false, true]);
    a();
    b();
    expect(window.listeners.size).toBe(1);
    expect(window.removeEventListener).not.toHaveBeenCalled();
  });

  it('follows another tab while this one shows a screen that does not subscribe (the grid, a camera, the grid again)', () => {
    const storage = memory();
    const window = events();
    const settings = new DeviceSettingsStore(() => storage, window);
    // Tab A on the grid: on, by default.
    const seen: boolean[] = [];
    const grid = settings.subscribe((value) => seen.push(value.tileActivity));
    // Tab A opens a camera: the grid's subscription ends.
    grid();
    // Tab B turns it off.
    const other = new DeviceSettingsStore(() => storage);
    other.set('tileActivity', false);
    window.fire('sw.device.tileActivity');
    // Tab A back on the grid, without a reload.
    settings.subscribe((value) => seen.push(value.tileActivity))();
    expect(seen).toEqual([true, false]);
    expect(settings.current.tileActivity).toBe(false);
  });
});

describe('one storage key per setting', () => {
  type Step = 'a' | 'b';
  /** Tab A sets `boxes`, tab B `boxesPeople`; `inside` runs B's change while A reads or writes storage. */
  function race(order: Step[] | 'b during a read' | 'b during a write') {
    const store = new Map<string, string>();
    let during: { on: 'get' | 'set'; run: () => void } | null = null;
    const shared = { getItem: (key: string) => store.get(key) ?? null, setItem: (key: string, value: string) => { store.set(key, value); } };
    const tabA = {
      getItem: (key: string) => {
        const value = shared.getItem(key);
        if (during?.on === 'get') { const { run } = during; during = null; run(); }
        return value;
      },
      setItem: (key: string, value: string) => {
        if (during?.on === 'set') { const { run } = during; during = null; run(); }
        shared.setItem(key, value);
      },
    };
    const a = new DeviceSettingsStore(() => tabA);
    const b = new DeviceSettingsStore(() => shared);
    // Both tabs show their settings; A's first read waits for its change, so B can change one while A reads.
    expect(b.current.boxesPeople).toBe(true);
    if (Array.isArray(order)) {
      for (const step of order) (step === 'a' ? a.set('boxes', false) : b.set('boxesPeople', false));
    } else {
      during = { on: order === 'b during a read' ? 'get' : 'set', run: () => b.set('boxesPeople', false) };
      a.set('boxes', false);
    }
    return new DeviceSettingsStore(() => shared).current;
  }

  it.each([
    [['a', 'b'] as Step[]],
    [['b', 'a'] as Step[]],
    ['b during a read' as const],
    ['b during a write' as const],
  ])('keeps both tabs’ changes to different settings, in every order (%s)', (order) => {
    expect(race(order)).toMatchObject({ boxes: false, boxesPeople: false });
  });

  it('writes only the setting changed, under its own key, at the moment of the change', () => {
    const storage = memory();
    const settings = new DeviceSettingsStore(() => storage);
    settings.set('boxesPeople', false);
    expect(storage.setItem.mock.calls).toEqual([['sw.device.boxesPeople', 'false']]);
    settings.set('liveHold', 'soonest');
    expect(storage.setItem.mock.lastCall).toEqual(['sw.device.liveHold', '"soonest"']);
  });

  it('reads the old single record once, carries each setting it holds over under its own key, and leaves it alone', () => {
    const old = '{"v":1,"boxes":false,"tileActivity":false,"liveHold":"dim"}';
    const storage = memory(old);
    storage.store.set('sw.device.tileActivity', 'true');
    const window = events();
    const settings = new DeviceSettingsStore(() => storage, window);
    // A setting already under its own key wins over the old record; a bad one in the old record reads as its default.
    expect(settings.current).toEqual({ ...DEVICE_DEFAULTS, boxes: false });
    expect(storage.store.get('sw.device.boxes')).toBe('false');
    expect(storage.store.get('sw.device.tileActivity')).toBe('true');
    expect(storage.store.has('sw.device.liveHold')).toBe(false);
    expect(storage.store.get('sw.device')).toBe(old);
    window.fire('sw.device.boxesPeople');
    expect(storage.getItem.mock.calls.filter(([key]) => key === 'sw.device')).toHaveLength(1);
    // A later page finds the setting under its own key.
    storage.store.delete('sw.device');
    expect(new DeviceSettingsStore(() => storage).current.boxes).toBe(false);
  });
});
