// What Settings → Storage shows, as plain functions over the
// admin mirror's items (storage locations, cameras, presets, the defaults) and the server's sampled `/status` and
// `/server-settings`, so it is tested without a browser:
//
// - **Footage**, by drive: locations whose `/status` rows carry the same volume ID are on one drive, and share its
//   used and free figures; the bar shows that drive once, with each location's footage in it, the stills when the
//   images location is on it too, what else uses it, and what is free. A location without a volume ID is a drive of
//   its own. Free space is never added across drives (two APFS volumes in one container share theirs).
// - **Away**: a footage location whose row says it isn't mounted. The page says which cameras record there and that
//   nothing is deleted from it while it's away; the sidebar's dot is amber (the server's storage component is
//   `degraded` for it too) and red while the server says storage `failed`.
// - **Stills and event pictures**: the images location, or the data folder (the server's `data_images`), never counted
//   under a footage location on the same drive.
// - **Set on the server's computer**: the footage cap and segment length with their commands, and their values only with
//   `server.settings`.
import type { Camera, DataImages, Mode, Profile, ServerSettings, Space, Status, Storage, StorageFault, Template, TimedStillsStatus } from '../../lib/sw/api';
import { effectiveValue } from './camera-facts';
import type { Item } from './engine';
import { reasonWords } from './lines';
import { NO_ATTENTION, type Attention } from './sections';
import { namesText } from '../words';

/** A storage location from the mirror, with its ID. */
export type Location = { readonly id: string; readonly item: Item<Storage> };

// --- Words -----------------------------------------------------------------------------------------------------

const UNITS = [[1e12, 'TB'], [1e9, 'GB'], [1e6, 'MB'], [1e3, 'kB']] as const;

/**
 * Bytes as the server's computer counts them (powers of 1000, as `spywake storage quota` takes them): "3.9 TB", "14 GB",
 * "100 GB". One decimal below 10 of a unit, whole numbers from there.
 */
export function bytesText(bytes: number): string {
  for (const [size, unit] of UNITS) {
    if (bytes >= size) {
      const value = bytes / size;
      const shown = value < 9.95 ? Math.round(value * 10) / 10 : Math.round(value);
      return `${shown.toLocaleString('en-GB')} ${unit}`;
    }
  }
  return `${Math.max(0, Math.round(bytes)).toLocaleString('en-GB')} bytes`;
}

/** "About 72 days" from the server's estimate; null when it has none. */
export function daysText(days: number | null | undefined): string | null {
  if (days === null || days === undefined || !Number.isFinite(days) || days < 0) return null;
  if (days < 1) return 'Less than a day';
  if (days >= 3650) return 'Over ten years';
  const whole = Math.round(days);
  return `About ${whole.toLocaleString('en-GB')} ${whole === 1 ? 'day' : 'days'}`;
}

// --- Cameras and their locations ---------------------------------------------------------------------------------

/** A camera as the page needs it: its name, its state, and its configuration (admin `camera` item) for its policy. */
export type CameraAt = { readonly name: string; readonly disabled: boolean; readonly camera: Pick<Camera, 'template_id' | 'settings'> | null };
type Streams = { readonly main?: Camera['settings']['main']; readonly sub?: Camera['settings']['sub'] };

const STREAMS: readonly Profile[] = ['main', 'sub'];

/**
 * The cameras whose streams save to `location` as the server resolves each one's policy (the camera's own value, its
 * preset's, the defaults'; 1.2). With `recording`, only streams that record (mode not `off`) of cameras that aren't
 * Disabled: who "records here". Without, every camera that names it, as the server's `in_use` refusal counts them.
 */
export function camerasAt(location: string, cameras: readonly CameraAt[], presets: ReadonlyMap<string, Pick<Template, 'settings'>>,
  defaults: Streams | undefined, recording: boolean): string[] {
  return cameras.filter(({ camera, disabled }) => {
    if (!camera || (recording && disabled)) return false;
    const preset = camera.template_id ? presets.get(camera.template_id) : undefined;
    return STREAMS.some((stream) => {
      if (effectiveValue(stream, 'location_id', camera, preset, defaults)?.value !== location) return false;
      return !recording || (effectiveValue(stream, 'mode', camera, preset, defaults)?.value as Mode | undefined) !== 'off';
    });
  }).map(({ name }) => name);
}

/**
 * What stops while `location` is away: the cameras none of whose recording
 * streams saves on a connected location (`connected`: a location the page has, not away), and, apart, the streams here
 * of cameras that have one on a connected location, which keeps recording.
 */
export function stoppedAt(location: string, cameras: readonly CameraAt[], presets: ReadonlyMap<string, Pick<Template, 'settings'>>,
  defaults: Streams | undefined, connected: (id: string) => boolean): { readonly cameras: string[]; readonly streams: { readonly name: string; readonly streams: Profile[] }[] } {
  const stopped: string[] = [];
  const streams: { name: string; streams: Profile[] }[] = [];
  for (const { name, camera, disabled } of cameras) {
    if (!camera || disabled) continue;
    const preset = camera.template_id ? presets.get(camera.template_id) : undefined;
    const at = (stream: Profile) => effectiveValue(stream, 'location_id', camera, preset, defaults)?.value;
    const recording = STREAMS.filter((stream) => (effectiveValue(stream, 'mode', camera, preset, defaults)?.value as Mode | undefined) !== 'off');
    const here = recording.filter((stream) => at(stream) === location);
    if (!here.length) continue;
    const carriesOn = recording.some((stream) => {
      const where = at(stream);
      return where !== location && typeof where === 'string' && connected(where);
    });
    if (carriesOn) streams.push({ name, streams: here });
    else stopped.push(name);
  }
  return { cameras: stopped, streams };
}

/** "Carport and Barn record here", "Carport records here", or nothing when no camera does. */
export function recordHereText(names: readonly string[]): string | null {
  if (!names.length) return null;
  return `${namesText(names)} ${names.length === 1 ? 'records' : 'record'} here`;
}

/**
 * The amber banner for a footage location that isn't connected: the cameras that stopped recording (`recording`:
 * every recording stream of theirs saves there), and apart the streams of cameras that keep recording elsewhere.
 */
export function awayBanner(name: string, recording: readonly string[],
  streams: readonly { readonly name: string; readonly streams: readonly Profile[] }[] = [],
  fault?: StorageFault | null): { readonly lead: string; readonly text: string } {
  const lead = fault ? faultWords(fault.code).lead(name) : `“${name}” isn’t connected.`;
  const parts = streams.flatMap((each) => each.streams.map((stream) => `${each.name}’s ${stream} stream`));
  const partly = parts.length ? `${namesText(parts)} ${parts.length === 1 ? 'isn’t' : 'aren’t'} recording` : null;
  if (!recording.length) {
    if (partly) return { lead, text: `${partly}; ${parts.length === 1 ? 'its' : 'their'} other ${parts.length === 1 ? 'stream carries' : 'streams carry'} on. The footage there plays again when it’s back.` };
    return { lead, text: 'No camera records there now. Its footage plays again when it’s back.' };
  }
  const one = recording.length === 1;
  return {
    lead,
    text: `${namesText(recording)} ${one ? 'isn’t' : 'aren’t'} recording; ${one ? 'its' : 'their'} live pictures carry on. `
      + (partly ? `${partly}. ` : '')
      + `${one ? 'Its' : 'Their'} footage plays again when it’s back.`,
  };
}

/** The line under a location that isn't connected, from a server that doesn't say why (no `fault`). */
export const AWAY_LINE = 'Not connected. Nothing is deleted from it while it’s away.';

/**
 * What a location's fault in `/status` says: the tag by its name, the lead of its banner, and its row's line
 * with the time the fault began.
 */
type FaultWords = {
  readonly tag: string;
  readonly lead: (name: string) => string;
  readonly since: (time: string) => string;
};

export const FAULTS: Readonly<Record<string, FaultWords>> = {
  not_mounted: { tag: 'Not connected', lead: (name) => `“${name}” isn’t connected.`, since: (time) => `Not connected since ${time}.` },
  not_answering: { tag: 'Not answering', lead: (name) => `“${name}”’s drive isn’t answering.`, since: (time) => `Its drive hasn’t answered since ${time}.` },
  checking: { tag: 'Checking', lead: (name) => `The server is still checking “${name}”.`, since: (time) => `The server has been checking it since ${time}.` },
  not_writable: { tag: 'Can’t write', lead: (name) => `The server can’t write to “${name}”.`, since: (time) => `The server hasn’t been able to write to it since ${time}.` },
  full: { tag: 'Full', lead: (name) => `“${name}”’s drive is full.`, since: (time) => `Its drive has been full since ${time}.` },
  io_error: { tag: 'Can’t open', lead: (name) => `The server can’t open “${name}”.`, since: (time) => `The server hasn’t been able to open it since ${time}.` },
  index_not_mounted: {
    tag: 'No index',
    lead: (name) => `The index’s drive isn’t connected, so “${name}” can’t be used.`,
    since: (time) => `The index’s drive hasn’t been connected since ${time}.`,
  },
};

/** A code this page doesn't know: it says only that the location isn't available. */
const UNKNOWN_FAULT: FaultWords = { tag: 'Not available', lead: (name) => `“${name}” isn’t available.`, since: (time) => `Not available since ${time}.` };

const faultWords = (code: string) => (Object.hasOwn(FAULTS, code) ? FAULTS[code] : UNKNOWN_FAULT);

/** The tag by a location's name while it isn't there: its fault's, or "Not connected" from a server that doesn't say. */
export function faultTag(space: Space | null): string {
  return space?.fault ? faultWords(space.fault.code).tag : 'Not connected';
}

/**
 * The line under a location that isn't there: its fault and when it began (`clock` gives the time of day), and for
 * footage that nothing is deleted from it meanwhile. From a server that doesn't say why: footage's AWAY_LINE, and
 * nothing for the images and index rows, as before.
 */
export function faultLine(space: Space | null, footage: boolean, clock: (ms: number) => string): string | null {
  if (!space?.fault) return footage ? AWAY_LINE : null;
  const said = faultWords(space.fault.code).since(clock(space.fault.since_us / 1000));
  return footage ? `${said} Nothing is deleted from it while it’s away.` : said;
}

/**
 * Why the server refused to remove a location, in words: `in_use` names the cameras that save there (or says the
 * defaults or a preset do); `removal_in_progress` gives the server's message when it has one (it can say the location
 * is still being checked), otherwise that footage of a camera being removed is still being deleted there.
 */
export function removalRefusal(code: string, using: readonly string[], message?: string): string | null {
  if (code === 'in_use') {
    if (!using.length) return 'The recording defaults or a preset save here. Choose another location for them first.';
    return `${namesText(using)} ${using.length === 1 ? 'records' : 'record'} here. Move ${using.length === 1 ? 'it' : 'them'} to another location first.`;
  }
  if (code === 'removal_in_progress') return message?.trim() || 'Footage of a camera being removed is still being deleted here.';
  if (code === 'images_offline') return 'The images folder is moved only on the server’s computer, with the server stopped.';
  return null;
}

// --- Footage, by drive -----------------------------------------------------------------------------------------

/** A footage location on a drive: its item, its row in `/status` (null before the server reports it), and whether it is away. */
type DriveLocation = {
  readonly id: string;
  readonly item: Item<Storage>;
  readonly space: Space | null;
  /** The server reports it not mounted: unplugged, or its directory couldn't be opened. */
  readonly away: boolean;
};

/** A part of a drive's bar. Footage parts are numbered in the order of the drive's locations, for their colours. */
export type Segment =
  | { readonly kind: 'footage'; readonly id: string; readonly name: string; readonly bytes: number; readonly index: number }
  | { readonly kind: 'stills' | 'other' | 'free' | 'used'; readonly bytes: number };

/** One drive: its footage locations and, when its figures are known, its bar. */
export type Drive = {
  /** The volume ID, or `location:<id>` for a location without one. */
  readonly key: string;
  readonly locations: readonly DriveLocation[];
  /**
   * Used plus free (always the drive's measured figures), the parts in order, and the largest Keep free on it. With a
   * known breakdown (`known`) the parts are each location's footage, the stills, other and free; without, used and free.
   */
  readonly bar: { readonly total: number; readonly segments: readonly Segment[]; readonly reserve: number; readonly known: boolean } | null;
};

const spaceOf = (status: Status | null, id: string) => status?.storage.find((space) => space.id === id) ?? null;
const known = (value: number | null | undefined): value is number => typeof value === 'number' && Number.isFinite(value);

/**
 * The footage locations grouped by drive, in the order given: locations whose rows carry the same volume ID are
 * one drive. The bar uses the first mounted location's used and free figures: they are the drive's, and its total is
 * always used plus free. Each location's footage, and the stills when the images location's row has the same volume
 * ID, are shown only when every one of them has a whole count (none partial or missing) and together they are no more
 * than the drive's use; what is left of it is "other". Otherwise the bar is used and free alone, never an uncounted
 * location's footage as "other". No bar while no location on it reports both figures.
 */
export function footageDrives(locations: readonly Location[], status: Status | null, images: Location | null): Drive[] {
  const drives = new Map<string, DriveLocation[]>();
  for (const { id, item } of locations) {
    if (item.value.purpose !== 'footage') continue;
    const space = spaceOf(status, id);
    const key = space?.volume_id ? `volume:${space.volume_id}` : `location:${id}`;
    const entry: DriveLocation = { id, item, space, away: space !== null && !space.mounted };
    const list = drives.get(key);
    if (list) list.push(entry);
    else drives.set(key, [entry]);
  }
  const stills = images ? spaceOf(status, images.id) : null;
  return [...drives].map(([key, list]): Drive => {
    const measured = list.find((each) => each.space?.mounted && known(each.space.used_bytes) && known(each.space.free_bytes))?.space;
    if (!measured) return { key, locations: list, bar: null };
    const used = measured.used_bytes!;
    const free = measured.free_bytes!;
    const reserve = Math.max(0, ...list.map((each) => each.item.value.reserve_bytes));
    const total = used + free;
    const segments: Segment[] = [];
    let counted = 0;
    let whole = true;
    list.forEach((each, index) => {
      const bytes = each.space?.mounted ? each.space.footage_bytes : null;
      if (!known(bytes) || each.space?.footage_partial) {
        whole = false;
        return;
      }
      counted += bytes;
      segments.push({ kind: 'footage', id: each.id, name: each.item.value.name, bytes, index });
    });
    const sameDrive = stills?.mounted && measured.volume_id && stills.volume_id === measured.volume_id;
    if (sameDrive) {
      if (known(stills.images_bytes)) {
        counted += stills.images_bytes;
        segments.push({ kind: 'stills', bytes: stills.images_bytes });
      } else {
        whole = false;
      }
    }
    if (!whole || counted > used) {
      return { key, locations: list, bar: { total, segments: [{ kind: 'used', bytes: used }, { kind: 'free', bytes: free }], reserve, known: false } };
    }
    segments.push({ kind: 'other', bytes: used - counted }, { kind: 'free', bytes: free });
    return { key, locations: list, bar: { total, segments, reserve, known: true } };
  });
}

/** Whether two `/status` rows are on one drive: both carry the same volume ID. */
function sameDrive(a: { readonly volume_id?: string | null } | null | undefined, b: { readonly volume_id?: string | null } | null | undefined): boolean {
  return !!a?.volume_id && a.volume_id === b?.volume_id;
}

/** Every footage location on the drive `row` is on (by volume ID), for "on the same drive as …"; none when it has no volume ID. */
export function footageOnDrive(row: { readonly volume_id?: string | null } | null | undefined, locations: readonly Location[], status: Status | null): Location[] {
  if (!row?.volume_id) return [];
  return locations.filter((each) => each.item.value.purpose === 'footage' && sameDrive(spaceOf(status, each.id), row));
}

// --- Stills and event pictures, the index -------------------------------------------------------------------------

/** Where the stills and event pictures are: the images location with its row, or the data folder with the server's figures. */
type ImagesPlace =
  | { readonly kind: 'location'; readonly location: Location; readonly space: Space | null }
  | { readonly kind: 'data'; readonly figures: DataImages | null };

export function imagesPlace(locations: readonly Location[], status: Status | null): ImagesPlace {
  const location = locations.find((each) => each.item.value.purpose === 'images');
  if (location) return { kind: 'location', location, space: spaceOf(status, location.id) };
  return { kind: 'data', figures: status?.data_images ?? null };
}

/** Where the index is: a location of its own with its row (the index row), or the data folder. */
type IndexPlace =
  | { readonly kind: 'location'; readonly location: Location; readonly space: Space | null }
  | { readonly kind: 'data' };

export function indexPlace(locations: readonly Location[], status: Status | null): IndexPlace {
  const location = locations.find((each) => each.item.value.purpose === 'index');
  return location ? { kind: 'location', location, space: spaceOf(status, location.id) } : { kind: 'data' };
}

// --- Attention ---------------------------------------------------------------------------------------------------

/**
 * Storage's dot in the sidebar: red while the server says its storage `failed`; amber while it says
 * `degraded` (a location away or unreadable, or the images folder away) or a footage location's row says it isn't
 * mounted; nothing otherwise, and nothing before the first `/status`.
 */
export function storageAttention(status: Status | null, locations: readonly Location[]): Attention {
  if (!status) return NO_ATTENTION;
  const state = status.components?.storage;
  if (state === 'failed') return { count: null, level: 'red' };
  const away = locations.some((each) => each.item.value.purpose === 'footage' && spaceOf(status, each.id)?.mounted === false);
  if (state === 'degraded' || away) return { count: null, level: 'amber' };
  return NO_ATTENTION;
}

// --- Set on the server's computer ---------------------------------------------------------------------------------------

/** A read-only row of what only the server's computer changes: its words, its command, and its value where the server sends it. */
export type OnMacRow = {
  readonly id: 'footage-cap' | 'segment-length';
  readonly title: string;
  readonly help: string;
  /** What Copy Command copies. */
  readonly command: string;
  /** The value, only with `server.settings` once read; null hides it. */
  readonly value: string | null;
};

/** The quota command, with `<size>` for the person to fill in, as the images move takes `<folder>`. */
const QUOTA_COMMAND = 'spywake storage quota <size>';
const SEGMENT_COMMAND = 'spywake config export server.toml';
export const IMAGES_MOVE_COMMAND = 'spywake analysis images move <folder>';

/**
 * The rows of Set on the server's computer on the Storage page: the footage cap and the segment length. Their values
 * (and the cap's location) only once `/server-settings` has answered (`shown`); until then, the commands alone.
 */
export function onMacRows(shown: ServerSettings | null, locations: readonly Location[]): OnMacRow[] {
  const capLocation = shown?.quota_location_id ? locations.find((each) => each.id === shown.quota_location_id) ?? null : null;
  let capHelp = 'For the default footage folder. Run `spywake storage quota` with a size such as 2TB, or none.';
  if (capLocation) capHelp = `For the default footage folder, ${capLocation.item.value.directory} (“${capLocation.item.value.name}”). Run \`spywake storage quota\` with a size such as 2TB, or none.`;
  else if (shown && shown.quota_bytes != null) capHelp = 'No footage location is in the default footage folder, so the cap isn’t in use. Run `spywake storage quota` with a size such as 2TB, or none.';
  return [
    {
      id: 'footage-cap',
      title: 'Footage cap',
      help: capHelp,
      command: QUOTA_COMMAND,
      value: shown ? (shown.quota_bytes == null ? 'No limit' : bytesText(shown.quota_bytes)) : null,
    },
    {
      id: 'segment-length',
      title: 'Footage segments',
      help: 'How long each footage file is. It’s in the [server] part of the file `spywake config export` writes, read back with `spywake config import`. Takes effect when the server starts.',
      command: SEGMENT_COMMAND,
      value: shown ? `${(shown.segment_us / 1_000_000).toLocaleString('en-GB')} s` : null,
    },
  ];
}

// --- Keep free, Keep stills up to -----------------------------------------------------------------------------------

/** Keep free as the field shows it: in GB, without trailing zeros. */
export function reserveField(bytes: number): string {
  return String(Math.round(bytes / 1e7) / 100);
}

/** What was typed into Keep free, in bytes: a number of GB from 0, up to two decimals; null when it isn't one. */
export function reserveBytes(typed: string): number | null {
  const text = typed.trim().replace(',', '.');
  if (!/^\d+(\.\d{1,2})?$/.test(text)) return null;
  const bytes = Math.round(Number(text) * 100) * 1e7;
  return Number.isSafeInteger(bytes) ? bytes : null;
}

/** Keep stills up to's choices (at least 1 GB, 20 GB by default), with the stored value added when it isn't one. */
export function stillsCapChoices(current: number | null | undefined): number[] {
  const choices = [1e9, 5e9, 10e9, 20e9, 50e9, 100e9, 200e9, 500e9];
  if (known(current) && !choices.includes(current)) choices.push(current);
  return choices.sort((a, b) => a - b);
}

/** Full-size timed stills space cap bounds: minimum 10 GB, default 100 GB. */
export const TIMED_STILLS_MIN_GB = 10;
export const TIMED_STILLS_DEFAULT_BYTES = 100_000_000_000;

/** Total full-size timed stills count and bytes summed across `/status.timed_stills`. */
export function timedStillsTotals(entries: readonly TimedStillsStatus[] | null | undefined): { readonly count: number; readonly bytes: number } | null {
  if (!entries) return null;
  let count = 0;
  let bytes = 0;
  for (const entry of entries) {
    count += entry.count;
    bytes += entry.bytes;
  }
  return { count, bytes };
}

/** "150 stills · 7.5 MB" from the summed `/status.timed_stills` totals. */
export function timedStillsTotalsText(totals: { readonly count: number; readonly bytes: number }): string {
  return `${totals.count.toLocaleString('en-GB')} ${totals.count === 1 ? 'still' : 'stills'} · ${bytesText(totals.bytes)}`;
}

// --- Edit Location ---------------------------------------------------------------------------------------------------

/** The fields Edit… changes, by name (`purpose` and `reserve_bytes` are always sent with them). */
export const LOCATION_FIELDS = ['name', 'directory', 'reserve_bytes'] as const;

/** A location's name as the server takes it: trimmed, 1 to 64 characters. */
export function nameValid(name: string): boolean {
  const trimmed = name.trim();
  return trimmed.length > 0 && trimmed.length <= 64;
}

/**
 * What the sheet says for a 422 on a location's folder: the server's answer says only "invalid value", so this says what
 * it needs (specific reasons from the server are a later card).
 */
export const FOLDER_REFUSED = 'The server can’t use this folder. It has to be an empty folder, or one this server used before, that the server can write to, and not another location’s.';

/**
 * A refused write of a location in words: a removal's own words first, then the server's reason,
 * then for a 422 with a reason the page doesn't know what the folder has to be. Null for any other refusal: the sheet gives the server's message.
 */
export function locationRefusal(refused: { readonly code: string; readonly message: string; readonly status: number; readonly reason?: string },
  using: readonly string[]): string | null {
  const known = removalRefusal(refused.code, using, refused.message);
  if (known) return known;
  const words = reasonWords(refused.reason);
  if (words) return `The server didn’t accept this location. ${words}`;
  return refused.status === 422 ? FOLDER_REFUSED : null;
}

/** The other location already using `directory` (the same path as it is stored), refused before anything is sent. */
export function folderTaken(directory: string, locations: readonly Location[], self: string | null): Location | null {
  return locations.find((each) => each.id !== self && each.item.value.directory === directory) ?? null;
}

/** A folder as the server takes it: an absolute path. The server checks the rest (an empty or marked directory, no links). */
export function folderValid(directory: string): boolean {
  return directory.trim().startsWith('/');
}
