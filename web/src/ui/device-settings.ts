// Settings kept for this device (this browser on this server), shown in Settings → This device: how the owner watches
// here, not anything about the server or the account. Each setting is one JSON value in `localStorage` under its own
// key (`sw.device.<name>`), read once and kept in memory, written when it changes, and read again when another tab
// writes one. Plain TypeScript, tested without a browser.
//
// To add a setting: add its field to `DeviceSettings` and its default and check to `FIELDS`. A stored value that is
// missing or fails its check reads as the default, so one bad value never costs the others. A change writes only its
// own key, and `setItem` is whole for one key, so two tabs can only race on the same setting, where the last change
// winning is right.
import type { Readable } from 'svelte/store';
import type { PictureFit } from './grid';

/** The key each setting is stored under: `sw.device.` and its name. */
export const DEVICE_SETTINGS_PREFIX = 'sw.device.';

/**
 * The old single record of every setting, before each had its own key: read for a setting not yet under its own key,
 * which is then written there. Left as it is; a later release drops it.
 */
export const OLD_DEVICE_SETTINGS_KEY = 'sw.device';

export type DeviceSettings = {
  /** Grid tiles show the class of an active incident: an outline in its colour and a chip naming it. */
  readonly tileActivity: boolean;
  /** Detection boxes over the picture, everywhere they appear: B, the Boxes button, its menu. */
  readonly boxes: boolean;
  /** The classes boxes are drawn for, by top-level class (a species follows its parent; Other: any other class). */
  readonly boxesPeople: boolean;
  readonly boxesVehicles: boolean;
  readonly boxesAnimals: boolean;
  readonly boxesOther: boolean;
  /** The live hold: "Boxes exact" holds live while boxes are drawn; "Picture soonest" never does. */
  readonly liveHold: 'exact' | 'soonest';
  /** Snapshots include the boxes. Kept with the device. */
  readonly snapshotBoxes: boolean;
  /** The text set for each camera, drawn on its picture, in the grid and open: on until switched off here, as in the Mac and iOS app. */
  readonly showCameraText: boolean;
  /** The same text in snapshots, whether or not it is shown. */
  readonly snapshotCameraText: boolean;
  /** How loud a camera is heard, 0 to 1. Whether one is heard at all is never kept: every camera opens silent. */
  readonly soundVolume: number;
  /** Clips are saved with their sound, where there is some. */
  readonly saveSound: boolean;
  /** How a single camera's picture fits its space, for every camera, apart from the grid's own setting (CAMFILL). */
  readonly cameraFit: PictureFit;
  /** The Events screen's class filter, as the address writes it (`person`, `deer`), kept between visits. The days are not kept: the screen opens on today. */
  readonly eventsClasses: readonly string[];
  /** The Events screen's camera filter, as camera IDs, kept between visits. */
  readonly eventsCameras: readonly string[];
};

type Field<T> = { readonly fallback: T; readonly check: (value: unknown) => value is T };

const isBoolean = (value: unknown): value is boolean => typeof value === 'boolean';
const oneOf = <T extends string>(...choices: T[]) => (value: unknown): value is T => choices.includes(value as T);
const on = { fallback: true, check: isBoolean };
const isStrings = (value: unknown): value is readonly string[] => Array.isArray(value) && value.every((each) => typeof each === 'string');
const noStrings: readonly string[] = Object.freeze([]);

const FIELDS: { readonly [K in keyof DeviceSettings]: Field<DeviceSettings[K]> } = {
  tileActivity: on,
  boxes: on,
  boxesPeople: on,
  boxesVehicles: on,
  boxesAnimals: on,
  boxesOther: on,
  liveHold: { fallback: 'exact', check: oneOf('exact', 'soonest') },
  snapshotBoxes: { fallback: false, check: isBoolean },
  showCameraText: on,
  snapshotCameraText: on,
  soundVolume: { fallback: 1, check: (value): value is number => typeof value === 'number' && value >= 0 && value <= 1 },
  saveSound: on,
  cameraFit: { fallback: 'fill', check: oneOf('fill', 'whole') },
  eventsClasses: { fallback: noStrings, check: isStrings },
  eventsCameras: { fallback: noStrings, check: isStrings },
};

const KEYS = Object.keys(FIELDS) as (keyof DeviceSettings)[];

/** Every setting at its default: what a new device has. */
export const DEVICE_DEFAULTS: DeviceSettings = Object.freeze(
  Object.fromEntries(KEYS.map((key) => [key, FIELDS[key].fallback])) as DeviceSettings,
);

/** The stored text as an object, or an empty one for nothing stored, text that is not JSON, or JSON that is not an object. */
function storedObject(text: string | null): Record<string, unknown> {
  const value = storedValue(text);
  return value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

/** The stored text's JSON value; undefined for nothing stored or text that is not JSON. */
function storedValue(text: string | null): unknown {
  if (text === null) return undefined;
  try { return JSON.parse(text); } catch { return undefined; }
}

/** Whether two values of one setting are the same: a list is the same when it holds the same items in the same order. */
function sameValue(a: unknown, b: unknown): boolean {
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((each, i) => each === b[i]);
  return a === b;
}

/** Whether two settings say the same thing. */
function sameDeviceSettings(a: DeviceSettings, b: DeviceSettings): boolean {
  return KEYS.every((key) => sameValue(a[key], b[key]));
}

type SettingsStorage = Pick<Storage, 'getItem' | 'setItem'>;
/** Where another tab's write is heard: the window's `storage` event. */
type StorageEvents = { addEventListener(type: 'storage', listener: (event: Pick<StorageEvent, 'key'>) => void): void };

/**
 * The device's settings as a store: `$deviceSettings` in a component, `current` anywhere else, `set` to change one.
 * Storage that cannot be read is the same as nothing stored, and storage that cannot be written keeps the change for
 * this visit only; neither says anything. Another tab's write is read whenever it happens, for the page's life, so a
 * screen that subscribes again after another screen (a camera) had none sees what the other tab chose meanwhile.
 */
export class DeviceSettingsStore implements Readable<DeviceSettings> {
  private value?: DeviceSettings;
  /** Changes whose write failed: kept for the visit over whatever is stored, and written again with the next change. */
  private unsaved: Partial<DeviceSettings> = {};
  private readonly subscribers = new Set<(value: DeviceSettings) => void>();

  constructor(private readonly storage: () => SettingsStorage | undefined, events?: StorageEvents) {
    // One listener for the page's life: the page has one store, and it never goes away.
    events?.addEventListener('storage', (event) => {
      if (event.key === null || event.key.startsWith(DEVICE_SETTINGS_PREFIX)) this.reload();
    });
  }

  /**
   * The settings now, read from storage the first time they are asked for. That first read takes a setting not yet
   * under its own key from the old single record, once, and writes it under its own key.
   */
  get current(): DeviceSettings {
    if (this.value) return this.value;
    const missing = KEYS.filter((key) => this.read(key) === null);
    if (missing.length) {
      const old = storedObject(this.readKey(OLD_DEVICE_SETTINGS_KEY));
      for (const key of missing) {
        if (FIELDS[key].check(old[key])) this.write({ [key]: old[key] });
      }
    }
    return this.value = this.fromStorage();
  }

  subscribe(run: (value: DeviceSettings) => void): () => void {
    this.subscribers.add(run);
    run(this.current);
    return () => {
      this.subscribers.delete(run);
    };
  }

  /** Changes one setting: shown at once, and written under its own key (with any change whose write failed earlier). */
  set<K extends keyof DeviceSettings>(key: K, value: DeviceSettings[K]): void {
    if (!FIELDS[key].check(value)) return;
    const now = this.current;
    this.write({ ...this.unsaved, [key]: value });
    this.publish({ ...now, [key]: value });
  }

  /** Writes each change under its own key; one whose write fails is kept for the visit. */
  private write(changes: Partial<DeviceSettings>): void {
    for (const key of Object.keys(changes) as (keyof DeviceSettings)[]) {
      try {
        const storage = this.storage();
        if (!storage) throw new Error('No storage');
        storage.setItem(DEVICE_SETTINGS_PREFIX + key, JSON.stringify(changes[key]));
        delete this.unsaved[key];
      } catch {
        this.unsaved = { ...this.unsaved, [key]: changes[key] };
      }
    }
  }

  /** Reads storage again (another tab wrote it). */
  reload(): void {
    this.publish(this.fromStorage());
  }

  /** The settings as stored, each under its own key, with this visit's unsaved changes over them. */
  private fromStorage(): DeviceSettings {
    const out: Record<string, unknown> = {};
    for (const key of KEYS) {
      const field = FIELDS[key] as Field<unknown>;
      const value = storedValue(this.read(key));
      out[key] = field.check(value) ? value : field.fallback;
    }
    return { ...out as DeviceSettings, ...this.unsaved };
  }

  private read(key: keyof DeviceSettings): string | null { return this.readKey(DEVICE_SETTINGS_PREFIX + key); }

  private readKey(key: string): string | null {
    try { return this.storage()?.getItem(key) ?? null; }
    catch { return null; }
  }

  private publish(next: DeviceSettings): void {
    if (this.value && sameDeviceSettings(this.value, next)) return;
    this.value = next;
    for (const run of [...this.subscribers]) run(next);
  }
}

/** The page's settings: one store per page. */
export const deviceSettings = new DeviceSettingsStore(
  () => (typeof localStorage === 'undefined' ? undefined : localStorage),
  typeof window === 'undefined' ? undefined : window,
);
