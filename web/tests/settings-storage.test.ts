// What Settings → Storage shows, from the
// mirror's locations and the server's `/status` and `/server-settings`, and the location
// writes through the settings writer.
// A location away; two locations on one drive; the `in_use` and `removal_in_progress` words; values hidden without
// `server.settings`; the sidebar's dot; a 412 on Edit… reviewed; Keep free sent with `purpose` and `reserve_bytes`.
import { get, writable } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import statusFixture from '../../crates/sw-api/fixtures/status.json';
import storageFixture from '../../crates/sw-api/fixtures/storage.json';
import serverSettingsFixture from '../../crates/sw-api/fixtures/server-settings.json';
import type { ApiError, Camera, Item_for_Storage, PutStorage, ServerSettings, Space, Status, Storage, Template } from '../src/lib/sw/api';
import type { Precondition, Result } from '../src/lib/sw/control';
import { FormDraft, ItemWriter, type EngineContext } from '../src/ui/settings/engine';
import { namesText } from '../src/ui/words';
import { pathField } from '../src/ui/settings/fields';
import {
  awayBanner, bytesText, camerasAt, daysText, FOLDER_REFUSED, folderTaken, footageDrives, footageOnDrive, imagesPlace, indexPlace, LOCATION_FIELDS, onMacRows,
  recordHereText, removalRefusal, stoppedAt, reserveBytes, reserveField, stillsCapChoices, storageAttention,
  TIMED_STILLS_DEFAULT_BYTES, TIMED_STILLS_MIN_GB, timedStillsTotals, timedStillsTotalsText,
  type CameraAt, type Location,
} from '../src/ui/settings/storage';
import { reserveChange, STATUS_DEADLINE_MS, STATUS_POLL_MS, statusFeedFor, storageAdapter, storagePut, type StatusFigures, type StorageClient } from '../src/ui/settings/storage-data';
import type { SessionStore } from '../src/ui/session';
import { searchSettings, SECTIONS } from '../src/ui/settings/sections';

const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });
const refused = (status: number, code: string, extra: Partial<ApiError> = {}): Result<never> => {
  const error: ApiError = { code, message: 'Refused.', ...extra };
  return { ok: false, kind: 'api', code: 'unknown', error, status };
};

const A = '00000000-0000-4000-8000-0000000000a1';
const B = '00000000-0000-4000-8000-0000000000b2';
const C = '00000000-0000-4000-8000-0000000000c3';
const IMAGES = '00000000-0000-4000-8000-0000000000d4';
const INDEX = '00000000-0000-4000-8000-0000000000e5';

const location = (id: string, name: string, purpose: Storage['purpose'] = 'footage', reserve = 0, version = 1): Location =>
  ({ id, item: { version, value: { name, directory: `/Volumes/${name}/spywake`, purpose, reserve_bytes: reserve } } });
const space = (id: string, extra: Partial<Space> = {}): Space => ({
  id, mounted: true, used_bytes: 4_300_000_000_000, free_bytes: 3_700_000_000_000, footage_bytes: 1_000_000_000_000,
  estimated_days: 72.4, write_bytes_per_second: 1_000_000, volume_id: 'v'.repeat(32), footage_partial: false, written_24h_bytes: null,
  images_bytes: null, ...extra,
});
const status = (storage: Space[], extra: Partial<Status> = {}): Status => ({
  ...(structuredClone(statusFixture) as unknown as Status), storage, ...extra,
});

describe('words', () => {
  it('says bytes as the server’s computer counts them, days as the server estimates them, and names as a list', () => {
    expect(bytesText(3_900_000_000_000)).toBe('3.9 TB');
    expect(bytesText(14_200_000_000)).toBe('14 GB');
    expect(bytesText(9_940_000_000)).toBe('9.9 GB');
    expect(bytesText(100_000_000_000)).toBe('100 GB');
    expect(bytesText(400_000)).toBe('400 kB');
    expect(bytesText(0)).toBe('0 bytes');
    expect(daysText(72.4)).toBe('About 72 days');
    expect(daysText(1.2)).toBe('About 1 day');
    expect(daysText(0.3)).toBe('Less than a day');
    expect(daysText(null)).toBeNull();
    expect(daysText(Number.POSITIVE_INFINITY)).toBeNull();
    expect(namesText(['Carport'])).toBe('Carport');
    expect(namesText(['Carport', 'Barn'])).toBe('Carport and Barn');
    expect(namesText(['Carport', 'Barn', 'Orchard'])).toBe('Carport, Barn and Orchard');
    expect(recordHereText([])).toBeNull();
    expect(recordHereText(['Carport'])).toBe('Carport records here');
    expect(recordHereText(['Carport', 'Barn'])).toBe('Carport and Barn record here');
  });

  it('reads Keep free in GB, with up to two decimals, and offers the stored stills cap among the choices', () => {
    expect(reserveBytes('100')).toBe(100_000_000_000);
    expect(reserveBytes(' 2.5 ')).toBe(2_500_000_000);
    expect(reserveBytes('0')).toBe(0);
    expect(reserveBytes('1,25')).toBe(1_250_000_000);
    expect(reserveBytes('1.255')).toBeNull();
    expect(reserveBytes('-1')).toBeNull();
    expect(reserveBytes('lots')).toBeNull();
    expect(reserveField(100_000_000_000)).toBe('100');
    expect(reserveField(2_500_000_000)).toBe('2.5');
    expect(stillsCapChoices(20e9)).toEqual([1e9, 5e9, 10e9, 20e9, 50e9, 100e9, 200e9, 500e9]);
    expect(stillsCapChoices(37e9)).toEqual([1e9, 5e9, 10e9, 20e9, 37e9, 50e9, 100e9, 200e9, 500e9]);
  });
});

describe('footage by drive (5.7)', () => {
  it('shows two locations on one drive as one drive, each location’s footage in its bar, the drive’s used and free once', () => {
    const locations = [location(A, 'Purple A', 'footage', 100e9), location(B, 'Purple B', 'footage', 50e9)];
    const figures = status([
      space(A, { footage_bytes: 2_000_000_000_000 }),
      space(B, { footage_bytes: 1_500_000_000_000 }),
    ]);
    const drives = footageDrives(locations, figures, null);
    expect(drives).toHaveLength(1);
    expect(drives[0].locations.map((each) => each.id)).toEqual([A, B]);
    const bar = drives[0].bar!;
    // Used plus free of the drive, once: 4.3 TB + 3.7 TB, never 16 TB.
    expect(bar.total).toBe(8_000_000_000_000);
    expect(bar.segments).toEqual([
      { kind: 'footage', id: A, name: 'Purple A', bytes: 2_000_000_000_000, index: 0 },
      { kind: 'footage', id: B, name: 'Purple B', bytes: 1_500_000_000_000, index: 1 },
      { kind: 'other', bytes: 800_000_000_000 },
      { kind: 'free', bytes: 3_700_000_000_000 },
    ]);
    // Keep free: the larger of the two locations' on that drive.
    expect(bar.reserve).toBe(100e9);
  });

  it('keeps the measured used and free; without a known, whole breakdown it shows used and free only', () => {
    const locations = [location(A, 'Purple A'), location(B, 'Purple B')];
    const usedOnly = [{ kind: 'used', bytes: 4_300_000_000_000 }, { kind: 'free', bytes: 3_700_000_000_000 }];
    // A location with no count yet: its footage is never shown as "Other".
    const unknown = footageDrives(locations, status([space(A, { footage_bytes: 1e11 }), space(B, { footage_bytes: null })]), null)[0].bar!;
    expect(unknown.total).toBe(8_000_000_000_000);
    expect(unknown.known).toBe(false);
    expect(unknown.segments).toEqual(usedOnly);
    // A partial count (the server is still counting it).
    const partial = footageDrives(locations, status([space(A, { footage_bytes: 1e11 }), space(B, { footage_bytes: 2e11, footage_partial: true })]), null)[0].bar!;
    expect(partial.known).toBe(false);
    expect(partial.segments).toEqual(usedOnly);
    // Counts over the measured use (sampled apart): the drive's figures stay, never a bigger drive.
    const over = footageDrives(locations, status([space(A, { footage_bytes: 3e12 }), space(B, { footage_bytes: 2e12 })]), null)[0].bar!;
    expect(over.total).toBe(8_000_000_000_000);
    expect(over.known).toBe(false);
    expect(over.segments).toEqual(usedOnly);
    // Whole and within the use: the breakdown.
    const whole = footageDrives(locations, status([space(A, { footage_bytes: 1e12 }), space(B, { footage_bytes: 2e12 })]), null)[0].bar!;
    expect(whole.known).toBe(true);
    expect(whole.segments.map((each) => each.kind)).toEqual(['footage', 'footage', 'other', 'free']);
  });

  it('keeps locations on different drives apart, and never adds their free space together', () => {
    const locations = [location(A, 'Purple'), location(B, 'Green')];
    const figures = status([space(A, { volume_id: '1'.repeat(32) }), space(B, { volume_id: '2'.repeat(32), free_bytes: 1e12, used_bytes: 1e12, footage_bytes: 5e11 })]);
    const drives = footageDrives(locations, figures, null);
    expect(drives.map((drive) => drive.locations.map((each) => each.id))).toEqual([[A], [B]]);
    expect(drives[1].bar!.total).toBe(2e12);
    expect(drives[1].bar!.segments.at(-1)).toEqual({ kind: 'free', bytes: 1e12 });
  });

  it('a location without a volume ID (older server, or none known) is a drive of its own', () => {
    const locations = [location(A, 'Purple A'), location(B, 'Purple B')];
    const figures = status([space(A, { volume_id: null }), space(B, { volume_id: null })]);
    expect(footageDrives(locations, figures, null).map((drive) => drive.key)).toEqual([`location:${A}`, `location:${B}`]);
  });

  it('puts the images location’s stills in the bar of the drive it is on; images in the data folder stay out of it', () => {
    const images = location(IMAGES, 'Images', 'images');
    const locations = [location(A, 'Purple'), images];
    const onDrive = status([space(A), space(IMAGES, { footage_bytes: null, estimated_days: null, images_bytes: 14_000_000_000 })]);
    const segments = footageDrives(locations, onDrive, images)[0].bar!.segments;
    expect(segments.find((each) => each.kind === 'stills')).toEqual({ kind: 'stills', bytes: 14_000_000_000 });
    expect(imagesPlace(locations, onDrive)).toMatchObject({ kind: 'location', location: images });
    expect(footageOnDrive(onDrive.storage[1], locations, onDrive).map((each) => each.id)).toEqual([A]);

    // In the data folder on the same drive: counted under the data folder, not as stills under the footage location.
    const data = status([space(A)], { data_images: { mounted: true, volume_id: 'v'.repeat(32), used_bytes: 4_300_000_000_000, free_bytes: 3_700_000_000_000, images_bytes: 14_000_000_000 } });
    const plain = [location(A, 'Purple')];
    expect(footageDrives(plain, data, null)[0].bar!.segments.map((each) => each.kind)).toEqual(['footage', 'other', 'free']);
    expect(imagesPlace(plain, data)).toEqual({ kind: 'data', figures: data.data_images });
    expect(footageOnDrive(data.data_images, plain, data).map((each) => each.id)).toEqual([A]);
    // Every footage location on that drive, not only the first.
    const two = [location(A, 'Purple A'), location(B, 'Purple B'), location(C, 'Elsewhere')];
    const both = status([space(A), space(B), space(C, { volume_id: '3'.repeat(32) })], { data_images: data.data_images });
    expect(footageOnDrive(both.data_images, two, both).map((each) => each.item.value.name)).toEqual(['Purple A', 'Purple B']);
    expect(footageOnDrive(null, two, both)).toEqual([]);
  });

  it('the index is its own location where one is configured, otherwise the data folder', () => {
    const index = location(INDEX, 'Index', 'index');
    expect(indexPlace([location(A, 'Purple'), index], status([space(A), space(INDEX, { footage_bytes: null })]))).toMatchObject({ kind: 'location', location: index });
    expect(indexPlace([location(A, 'Purple')], status([space(A)]))).toEqual({ kind: 'data' });
    // Index locations are never footage drives.
    expect(footageDrives([location(A, 'Purple'), index], null, null).map((drive) => drive.key)).toEqual([`location:${A}`]);
  });
});

describe('a location away', () => {
  const defaults = { main: [{ key: 'location_id', value: A }, { key: 'mode', value: 'continuous' }], sub: [{ key: 'location_id', value: A }, { key: 'mode', value: 'continuous' }] };
  const own = (main: string, mode = 'continuous') => ({ template_id: null, settings: { main: [{ key: 'location_id', value: main }, { key: 'mode', value: mode }], sub: [{ key: 'mode', value: 'off' }] } }) as Pick<Camera, 'template_id' | 'settings'>;
  const presets = new Map<string, Template>([['p', { name: 'Green', settings: { main: [{ key: 'location_id', value: B }], sub: [{ key: 'location_id', value: B }] } } as unknown as Template]]);
  const cameras: CameraAt[] = [
    { name: 'Carport', disabled: false, camera: own(B) },
    { name: 'Barn', disabled: false, camera: { template_id: 'p', settings: { main: [], sub: [] } } },
    { name: 'Front porch', disabled: false, camera: { template_id: null, settings: { main: [], sub: [] } } },
    { name: 'Shed', disabled: true, camera: own(B) },
    { name: 'Gate', disabled: false, camera: own(B, 'off') },
  ];

  it('is marked from its row, with the cameras that record there and the banner', () => {
    const locations = [location(A, 'Disk One 8TB'), location(B, 'Disk Two 2TB')];
    const figures = status([space(A, { volume_id: '1'.repeat(32) }), space(B, { mounted: false, volume_id: null, used_bytes: null, free_bytes: null, footage_bytes: null, estimated_days: null, footage_partial: true })]);
    const drives = footageDrives(locations, figures, null);
    const away = drives.flatMap((drive) => drive.locations.filter((each) => each.away));
    expect(away.map((each) => each.id)).toEqual([B]);
    expect(drives.find((drive) => drive.locations[0].id === B)!.bar).toBeNull();
    // Who records there, as the server resolves each camera's policy: its own value, its preset's, the defaults'.
    const recording = camerasAt(B, cameras, presets, defaults, true);
    expect(recording).toEqual(['Carport', 'Barn']);
    expect(camerasAt(A, cameras, presets, defaults, true)).toEqual(['Front porch']);
    expect(awayBanner('Disk Two 2TB', recording)).toEqual({
      lead: '“Disk Two 2TB” isn’t connected.',
      text: 'Carport and Barn aren’t recording; their live pictures carry on. Their footage plays again when it’s back.',
    });
    expect(awayBanner('Disk Two 2TB', ['Carport']).text).toBe('Carport isn’t recording; its live pictures carry on. Its footage plays again when it’s back.');
    expect(awayBanner('Disk Two 2TB', []).text).toBe('No camera records there now. Its footage plays again when it’s back.');
  });

  it('the banner names cameras that stopped recording, and separately the streams of those that record elsewhere too', () => {
    // Yard: main on the connected drive A, sub on the away drive B, both recording.
    const yard: CameraAt = { name: 'Yard', disabled: false, camera: { template_id: null, settings: {
      main: [{ key: 'location_id', value: A }, { key: 'mode', value: 'continuous' }],
      sub: [{ key: 'location_id', value: B }, { key: 'mode', value: 'continuous' }],
    } } as Pick<Camera, 'template_id' | 'settings'> };
    const stopped = stoppedAt(B, [...cameras, yard], presets, defaults, (id) => id !== B);
    expect(stopped).toEqual({ cameras: ['Carport', 'Barn'], streams: [{ name: 'Yard', streams: ['sub'] }] });
    expect(awayBanner('Disk Two 2TB', stopped.cameras, stopped.streams).text)
      .toBe('Carport and Barn aren’t recording; their live pictures carry on. Yard’s sub stream isn’t recording. Their footage plays again when it’s back.');
    // Only a stream: the camera is still recording.
    const only = stoppedAt(B, [yard], presets, defaults, (id) => id !== B);
    expect(only).toEqual({ cameras: [], streams: [{ name: 'Yard', streams: ['sub'] }] });
    expect(awayBanner('Disk Two 2TB', only.cameras, only.streams).text).toBe('Yard’s sub stream isn’t recording; its other stream carries on. The footage there plays again when it’s back.');
    // The plain cases, unchanged.
    expect(stoppedAt(B, cameras, presets, defaults, (id) => id !== B)).toEqual({ cameras: ['Carport', 'Barn'], streams: [] });
    expect(awayBanner('Disk Two 2TB', ['Carport']).text).toBe('Carport isn’t recording; its live pictures carry on. Its footage plays again when it’s back.');
  });

  it('a camera with every stream on a location away or unknown has stopped; only a stream on a connected one carries on', () => {
    // Split: main on B, sub on C.
    const split: CameraAt = { name: 'Split', disabled: false, camera: { template_id: null, settings: {
      main: [{ key: 'location_id', value: B }, { key: 'mode', value: 'continuous' }],
      sub: [{ key: 'location_id', value: C }, { key: 'mode', value: 'continuous' }],
    } } as Pick<Camera, 'template_id' | 'settings'> };
    // Both away: each banner says the camera stopped, and neither claims the other stream carries on.
    const onlyA = (id: string) => id === A;
    expect(stoppedAt(B, [split], presets, defaults, onlyA)).toEqual({ cameras: ['Split'], streams: [] });
    expect(stoppedAt(C, [split], presets, defaults, onlyA)).toEqual({ cameras: ['Split'], streams: [] });
    // C unknown (not one of the locations the page has): the same.
    expect(stoppedAt(B, [split], presets, defaults, () => false)).toEqual({ cameras: ['Split'], streams: [] });
    // One away, one connected: unchanged, the other stream carries on.
    expect(stoppedAt(B, [split], presets, defaults, (id) => id !== B)).toEqual({ cameras: [], streams: [{ name: 'Split', streams: ['main'] }] });
  });

  it('gives the sidebar an amber dot while a location is away, a red one while storage failed, none otherwise', () => {
    const locations = [location(A, 'Purple'), location(B, 'Green')];
    const ready = { ...statusFixture.components, storage: 'ready' };
    expect(storageAttention(null, locations)).toEqual({ count: null, level: 'none' });
    expect(storageAttention(status([space(A), space(B)], { components: ready }), locations).level).toBe('none');
    // A footage location not mounted is amber even before the server's component says so.
    expect(storageAttention(status([space(A), space(B, { mounted: false })], { components: ready }), locations).level).toBe('amber');
    // The server's own verdict: degraded (the images folder away, say) is amber, failed is red.
    expect(storageAttention(status([space(A), space(B)], { components: { ...ready, storage: 'degraded' } }), locations).level).toBe('amber');
    expect(storageAttention(status([space(A), space(B, { mounted: false })], { components: { ...ready, storage: 'failed' } }), locations).level).toBe('red');
    // An index or images row not mounted isn't counted by itself (images are unverified until the first look).
    expect(storageAttention(status([space(A), space(IMAGES, { mounted: false })], { components: ready }), [...locations.slice(0, 1), location(IMAGES, 'Images', 'images')]).level).toBe('none');
  });
});

describe('removing a location is refused in words (4.4)', () => {
  it('in_use names the cameras that save there; removal_in_progress says footage is still being deleted', () => {
    expect(removalRefusal('in_use', ['Carport', 'Barn'])).toBe('Carport and Barn record here. Move them to another location first.');
    expect(removalRefusal('in_use', ['Carport'])).toBe('Carport records here. Move it to another location first.');
    expect(removalRefusal('in_use', [])).toBe('The recording defaults or a preset save here. Choose another location for them first.');
    expect(removalRefusal('removal_in_progress', [])).toBe('Footage of a camera being removed is still being deleted here.');
    expect(removalRefusal('images_offline', [])).toContain('server’s computer');
    expect(removalRefusal('invalid_value', [])).toBeNull();
  });

  it('removal_in_progress gives the server’s message when it has one; a folder in use names its location', () => {
    expect(removalRefusal('removal_in_progress', [], 'The location is still being checked.')).toBe('The location is still being checked.');
    expect(removalRefusal('removal_in_progress', [], '')).toBe('Footage of a camera being removed is still being deleted here.');
    const locations = [location(A, 'Archive'), location(B, 'Purple')];
    expect(folderTaken('/Volumes/Archive/spywake', locations, null)?.item.value.name).toBe('Archive');
    expect(folderTaken('/Volumes/Archive/spywake', locations, A)).toBeNull();
    expect(folderTaken('/Volumes/Archive/other', locations, null)).toBeNull();
    expect(FOLDER_REFUSED).toBe('The server can’t use this folder. It has to be an empty folder, or one this server used before, that the server can write to, and not another location’s.');
  });

  it('in_use counts every camera that names the location, recording or not', () => {
    const off = { name: 'Gate', disabled: true, camera: { template_id: null, settings: { main: [{ key: 'location_id', value: B }, { key: 'mode', value: 'off' }], sub: [] } } } as CameraAt;
    expect(camerasAt(B, [off], new Map(), undefined, true)).toEqual([]);
    expect(camerasAt(B, [off], new Map(), undefined, false)).toEqual(['Gate']);
  });
});

describe('set on the server’s computer (1.10, 3.3)', () => {
  const settings = serverSettingsFixture as ServerSettings;
  const locations = [{ id: storageFixture.id, item: { version: 1, value: storageFixture.value as Storage } }];

  it('shows the commands alone before the server answers', () => {
    const rows = onMacRows(null, locations);
    expect(rows.map((row) => row.id)).toEqual(['footage-cap', 'segment-length']);
    expect(rows.map((row) => row.value)).toEqual([null, null]);
    expect(rows.map((row) => row.command)).toEqual(['spywake storage quota <size>', 'spywake config export server.toml']);
    expect(rows[0].help).not.toContain('/Volumes');
  });

  it('once it answers, the cap, its location and the segment length', () => {
    const rows = onMacRows(settings, locations);
    expect(rows.map((row) => row.value)).toEqual(['2 TB', '60 s']);
    expect(rows[0].help).toContain('For the default footage folder, /Volumes/Footage (“Footage”).');
    expect(onMacRows({ ...settings, quota_bytes: null }, locations)[0].value).toBe('No limit');
    // A cap whose location isn't configured isn't in use.
    expect(onMacRows({ ...settings, quota_location_id: null }, locations)[0].help).toContain('the cap isn’t in use');
  });
});

/** A fake server holding one location, applying PUTs and DELETEs with If-Match as the API does. */
class Server implements StorageClient {
  item: Item_for_Storage = structuredClone(storageFixture) as Item_for_Storage;
  readonly puts: { body: PutStorage; condition: Precondition }[] = [];
  deleteAnswer: Result<unknown> | null = null;

  storage = async (): Promise<Result<Item_for_Storage>> => ok(structuredClone(this.item));
  putStorage = async (_id: string, body: PutStorage, condition: Precondition): Promise<Result<Item_for_Storage>> => {
    this.puts.push({ body: structuredClone(body), condition });
    if ('match' in condition && condition.match !== `"${this.item.version}"`) return refused(412, 'stale_version', { current_version: this.item.version });
    this.item = { ...this.item, version: this.item.version + 1, value: { ...body, name: body.name.trim() } };
    return ok(structuredClone(this.item));
  };
  deleteStorage = async (_id: string, match: string): Promise<Result<unknown>> => {
    if (this.deleteAnswer) return this.deleteAnswer;
    return match === `"${this.item.version}"` ? ok({ id: this.item.id, version: this.item.version }) : refused(412, 'stale_version');
  };
  /** Another admin's change. */
  change(value: Partial<Storage>) {
    this.item = { ...this.item, version: this.item.version + 1, value: { ...this.item.value, ...value } };
  }
}

const context: EngineContext = { connected: () => true };
const writerFor = (server: Server) => new ItemWriter<Storage>(storageAdapter(server, server.item.id, () => null), context,
  { version: server.item.version, value: server.item.value });
const formFor = (writer: ItemWriter<Storage>) => new FormDraft<Storage>(writer.begin(), LOCATION_FIELDS, (value, key) => pathField(value, key),
  (value, key, field) => ({ ...value, [key]: field }));

describe('location writes through the engine', () => {
  it('Keep free sends the whole location, purpose and reserve_bytes included, with If-Match', async () => {
    const server = new Server();
    const writer = writerFor(server);
    const outcome = await writer.save(writer.begin(), reserveChange(250e9));
    expect(outcome.kind).toBe('saved');
    expect(server.puts).toEqual([{ body: { name: 'Footage', directory: '/Volumes/Footage', purpose: 'footage', reserve_bytes: 250e9 }, condition: { match: '"1"' } }]);
    expect(storagePut({ name: 'x', directory: '/x', purpose: 'images', reserve_bytes: 0 })).toEqual({ name: 'x', directory: '/x', purpose: 'images', reserve_bytes: 0 });
  });

  it('Keep free after a rename elsewhere is sent again on the current item; after a Keep free elsewhere it is a conflict', async () => {
    const server = new Server();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.change({ name: 'Renamed' });
    const resent = await writer.save(baseline, reserveChange(5e9));
    expect(resent.kind).toBe('saved');
    expect(server.item.value).toMatchObject({ name: 'Renamed', reserve_bytes: 5e9 });

    const second = writer.begin();
    server.change({ reserve_bytes: 7e9 });
    const conflict = await writer.save(second, reserveChange(9e9));
    expect(conflict).toMatchObject({ kind: 'conflict', moved: ['reserve_bytes'] });
    expect(server.item.value.reserve_bytes).toBe(7e9);
  });

  it('a 412 on Edit… is reviewed, field by field, and nothing is sent again by itself', async () => {
    const server = new Server();
    const writer = writerFor(server);
    const form = formFor(writer);
    form.edit('name', 'Front drive');
    form.edit('reserve_bytes', 200e9);
    // Another admin changes the name and the folder while the sheet is open; this page's mirror hasn't seen it.
    server.change({ name: 'Elsewhere', directory: '/Volumes/Other' });
    const outcome = await writer.save(form.baseline, form.change());
    expect(outcome.kind).toBe('review');
    expect(server.puts).toHaveLength(1);
    if (outcome.kind !== 'review') return;
    expect(form.review(outcome.current)).toEqual([
      { key: 'name', theirs: 'Elsewhere', yours: 'Front drive' },
      { key: 'directory', theirs: '/Volumes/Other', yours: '/Volumes/Footage' },
    ]);
    // The person keeps their name and takes the other folder; Save sends that on the current version.
    form.resolve(outcome.current, { name: 'yours', directory: 'theirs' });
    const again = await writer.save(form.baseline, form.change());
    expect(again.kind).toBe('saved');
    expect(server.item.value).toEqual({ name: 'Front drive', directory: '/Volumes/Other', purpose: 'footage', reserve_bytes: 200e9 });
    expect(server.puts.at(-1)!.condition).toEqual({ match: '"2"' });
  });

  it('removing a location the server refuses gives the refusal’s code for its words', async () => {
    const server = new Server();
    const writer = writerFor(server);
    server.deleteAnswer = refused(409, 'in_use');
    expect(await writer.remove(writer.begin())).toMatchObject({ kind: 'refused', status: 409, code: 'in_use' });
    server.deleteAnswer = refused(409, 'removal_in_progress');
    expect(await writer.remove(writer.begin())).toMatchObject({ kind: 'refused', code: 'removal_in_progress' });
    server.deleteAnswer = null;
    expect(await writer.remove(writer.begin())).toEqual({ kind: 'deleted' });
  });
});

describe('the /status feed', () => {
  afterEach(() => { vi.useRealTimers(); });

  /** A session with what the feed reads: role, access, the event socket, the sign-in generation and `/status`. */
  function fakeSession() {
    const recorder = writable({ info: {}, session: { role: 'admin', principal_id: 'p1' } });
    const access = writable<'current' | 'checking' | 'check-failed'>('current');
    const connection = writable({ down: false, retryAt: null });
    const signIn = writable<number | null>(1);
    const reads: AbortSignal[] = [];
    let answer: Status = status([space(A)], { components: { recorder: 'running', storage: 'degraded' } } as Partial<Status>);
    let hold: Promise<void> | null = null;
    const client = {
      status: async (signal?: AbortSignal): Promise<Result<Status>> => {
        reads.push(signal!);
        if (hold) await hold;
        return ok(answer);
      },
    };
    const session = {
      subscribe: signIn.subscribe, signInGeneration: () => get(signIn), recorder, access, connection, client,
      checkAccess: async () => { access.set('checking'); },
    } as unknown as SessionStore;
    return {
      session, reads, access, signIn,
      answer: (next: Status) => { answer = next; },
      hold: (until: Promise<void> | null) => { hold = until; },
    };
  }

  it('never shows an earlier sign-in’s figures, nor any after access is lost', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = statusFeedFor(fake.session, { visibility: null });
    let seen: StatusFigures | null = null;
    let stop = feed.subscribe((figures) => { seen = figures; });
    await vi.advanceTimersByTimeAsync(0);
    expect(seen!.status?.components.storage).toBe('degraded');
    // The last subscriber leaves; the person signs out and someone signs in again.
    stop();
    fake.signIn.set(null);
    fake.signIn.set(2);
    fake.hold(new Promise(() => {}));
    const first: StatusFigures[] = [];
    stop = feed.subscribe((figures) => { first.push(figures); });
    expect(first[0].status).toBeNull();
    stop();

    // Access lost while watched: the figures go at once.
    const other = fakeSession();
    const watched: StatusFigures[] = [];
    const end = statusFeedFor(other.session, { visibility: null }).subscribe((figures) => { watched.push(figures); });
    await vi.advanceTimersByTimeAsync(0);
    expect(watched.at(-1)!.status).not.toBeNull();
    other.access.set('checking');
    expect(watched.at(-1)!.status).toBeNull();
    end();
  });

  it('gives up on a read after its deadline, and the next poll brings fresh figures', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    let release!: () => void;
    fake.hold(new Promise<void>((done) => { release = done; }));
    const seen: StatusFigures[] = [];
    const stop = statusFeedFor(fake.session, { visibility: null }).subscribe((figures) => { seen.push(figures); });
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(STATUS_DEADLINE_MS);
    expect(fake.reads[0].aborted).toBe(true);
    expect(seen.at(-1)!.failed).toBe(true);
    fake.hold(null);
    fake.answer(status([space(A)], { components: { recorder: 'running', storage: 'ready' } } as Partial<Status>));
    await vi.advanceTimersByTimeAsync(STATUS_POLL_MS);
    expect(fake.reads).toHaveLength(2);
    expect(seen.at(-1)).toMatchObject({ failed: false, status: { components: { storage: 'ready' } } });
    // The stalled answer, arriving late, changes nothing.
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(seen.at(-1)!.status?.components.storage).toBe('ready');
    stop();
  });
});

describe('search', () => {
  it('offers a row whose control needs a capability only with it', () => {
    const storage = SECTIONS.filter((section) => section.id === 'storage');
    expect(searchSettings('stills space', storage, []).map((hit) => hit.row?.id)).toEqual(['stills-cap']);
    // Rows that need nothing are found either way.
    expect(searchSettings('keep free', storage, []).map((hit) => hit.row?.id)).toEqual(['keep-free']);
    // Full-size stills cap needs stills.timed.
    expect(searchSettings('full-size stills', storage, []).map((hit) => hit.row?.id)).toEqual([]);
    expect(searchSettings('full-size stills', storage, ['stills.timed']).map((hit) => hit.row?.id)).toEqual(['timed-stills-cap']);
  });
});

describe('Full-size stills space cap and totals', () => {
  it('enforces the 10 GB minimum and 100 GB default, and sums count and bytes across /status.timed_stills', () => {
    expect(TIMED_STILLS_MIN_GB).toBe(10);
    expect(TIMED_STILLS_DEFAULT_BYTES).toBe(100_000_000_000);
    expect(timedStillsTotals(undefined)).toBeNull();
    expect(timedStillsTotals([])).toEqual({ count: 0, bytes: 0 });
    expect(timedStillsTotals([
      { camera_id: A, count: 120, bytes: 6_000_000, newest_us: 100, skipped: 0 },
      { camera_id: B, count: 30, bytes: 1_500_000, newest_us: 200, skipped: 4 },
    ])).toEqual({ count: 150, bytes: 7_500_000 });
    expect(timedStillsTotalsText({ count: 150, bytes: 7_500_000 })).toBe('150 stills · 7.5 MB');
    expect(timedStillsTotalsText({ count: 1, bytes: 36_000 })).toBe('1 still · 36 kB');
    expect(timedStillsTotalsText({ count: 0, bytes: 0 })).toBe('0 stills · 0 bytes');
  });
});
