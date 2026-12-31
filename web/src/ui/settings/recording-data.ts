// What the Recording pieces read: the defaults, the presets, each camera's item and the
// footage locations as the admin mirror has them, and the server's storage figures from `GET /status`, from
// Settings' shared feed (`statusFeedFor` in storage-data.ts).
import { derived, type Readable } from 'svelte/store';
import type { Camera, Status, Storage, Template } from '../../lib/sw/api';
import type { MirrorState } from '../../lib/sw/mirror';
import { itemIn, itemsIn } from '../mirror-items';
import type { Item } from './engine';
import type { Profiles } from './recording';

/** The layers and locations the Recording rows need, from the admin mirror. */
export type RecordingMirror = {
  readonly defaults: Item<Profiles> | null;
  readonly presets: ReadonlyMap<string, Item<Template>>;
  readonly cameras: ReadonlyMap<string, Item<Camera>>;
  /** Footage locations only (purpose footage), by ID. */
  readonly locations: ReadonlyMap<string, Storage>;
};

export function recordingMirror(entries: MirrorState | null): RecordingMirror {
  return {
    defaults: itemIn(entries, 'defaults'),
    presets: itemsIn(entries, 'template'),
    cameras: itemsIn(entries, 'camera'),
    locations: new Map([...itemsIn(entries, 'storage')].filter(([, { value }]) => value.purpose === 'footage').map(([id, { value }]) => [id, value])),
  };
}

/** The values alone, as `layersFor` and `effects` take them. */
export function mirrorValues(mirror: RecordingMirror) {
  return {
    defaults: mirror.defaults?.value ?? null,
    presets: new Map([...mirror.presets].map(([id, item]) => [id, item.value])),
    cameras: new Map([...mirror.cameras].map(([id, item]) => [id, item.value])),
  };
}

/** Whether each footage location is connected, from the status (unknown locations count as connected). */
export function connectedLocations(status: Readable<Status | null>): Readable<ReadonlyMap<string, boolean>> {
  return derived(status, (value) => new Map((value?.storage ?? []).map((space) => [space.id, space.mounted])));
}
