// Recording and retention: the policy keys of each stream as
// the defaults, a preset and a camera's own values give them, the words each row shows, the Record pop-up's nine
// combinations, the UI's limits for new entries, and the changes each row makes. Plain TypeScript with no component,
// so it is tested without a browser.
//
// A value's source is resolved here from the three layers the admin mirror carries (the defaults item, the preset a
// camera follows, the camera's own values), as `GET /cameras/{id}/effective` resolves it: the camera's own value wins,
// then the preset's, then the defaults'. Resolving from the mirror keeps every row live as another device changes a
// layer, and the versions of the layers are the row's dependencies.
import type { Camera, Mode, Profiles_for_Array_of_ReadSetting, PutCamera, PutProfiles_for_Array_of_Setting, ReadSetting, RetentionChange, Status, Template, TimedStillsStatus } from '../../lib/sw/api';
import { formatClock } from '../tile-state';
import { cameraPut } from './camera-writes';
import { sameValue, type Change, type FieldKey, type Fields, type Outcome } from './engine';
import { leafKey, pathField } from './fields';
import { bytesText, timedStillsTotals } from './storage';
import { capital } from '../words';
import { POLICY_KEYS, recordChoice, type RecordChoice } from './camera-facts';

export type Stream = 'main' | 'sub';
export const STREAMS: readonly Stream[] = ['main', 'sub'];

export type PolicyKey = typeof POLICY_KEYS[number];
/** Policy keys that belong only on the main stream (refused on sub). */
export const MAIN_ONLY_KEYS: readonly PolicyKey[] = ['timed_stills'];
/** The keys that decide how long footage is kept: a change to one goes through the retention estimate. */
const LIMIT_KEYS: readonly PolicyKey[] = ['max_age_us', 'max_bytes'];

/** Profiles as the defaults hold them, and as a preset and a camera hold their own values (sparse). */
export type Profiles = Profiles_for_Array_of_ReadSetting;

// --- The Record pop-up ---------------------------------------------------------------------------------------

/** One stream's mode in words, for the per-stream page. */
export const MODE_CHOICES: readonly { readonly mode: Mode; readonly label: string }[] = [
  { mode: 'continuous', label: 'All the time' },
  { mode: 'incidents', label: 'Around events' },
  { mode: 'off', label: 'Off' },
];

// --- Words for values ---------------------------------------------------------------------------------------------

const DAY_US = 86_400_000_000;
const GB = 1_000_000_000;

/** "5 s", "2.5 s", "2 min", "1 min 30 s". */
export function durationWords(us: unknown): string {
  if (typeof us !== 'number' || !Number.isFinite(us)) return 'Not set';
  const seconds = us / 1_000_000;
  if (seconds >= 60 && Number.isInteger(seconds)) {
    const minutes = Math.floor(seconds / 60);
    const rest = seconds % 60;
    return rest ? `${minutes} min ${rest} s` : `${minutes} min`;
  }
  return `${Number(seconds.toFixed(2))} s`;
}

/** "Until space is needed", "1 day", "14 days", "1 year", "36 hours". */
export function keepWords(us: unknown): string {
  if (typeof us !== 'number' || !Number.isFinite(us)) return 'Not set';
  if (us === 0) return 'Until space is needed';
  if (us === 365 * DAY_US) return '1 year';
  const days = us / DAY_US;
  if (Number.isInteger(days)) return days === 1 ? '1 day' : `${days} days`;
  const hours = us / 3_600_000_000;
  if (Number.isInteger(hours)) return hours === 1 ? '1 hour' : `${hours} hours`;
  return `${Number(days.toFixed(2))} days`;
}

/** "No limit", "250 GB", "1 TB", "1.5 TB". */
export function sizeWords(bytes: unknown): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes)) return 'Not set';
  if (bytes === 0) return 'No limit';
  if (bytes >= 1000 * GB) return `${Number((bytes / (1000 * GB)).toFixed(2))} TB`;
  return `${Number((bytes / GB).toFixed(2))} GB`;
}

/** Keep footage's choices: Until space is needed, 1, 3, 7, 14, 30, 60, 90 days, 1 year; then Custom…. */
export const KEEP_CHOICES: readonly number[] = [0, 1, 3, 7, 14, 30, 60, 90, 365].map((days) => days * DAY_US);
/** Use at most's choices, for each camera and stream. */
export const SIZE_CHOICES: readonly number[] = [0, 50, 100, 250, 500, 1000, 2000, 4000].map((gb) => gb * GB);
export const DAY = DAY_US;
export const GIGABYTE = GB;

// --- Full-size timed stills (capability stills.timed) -------------------------------------------------------

/** Choices for full-size timed stills: Off (0), or every 10, 30 or 60 seconds. */
export const TIMED_STILLS_CHOICES = [0, 10, 30, 60] as const;

/**
 * Fallback mean size of a 1920-wide WebP full-size timed still when fewer than 20 stills are kept so far.
 * Based on nine 4K cameras (180 to 536 KB each, mean 318,516 bytes).
 */
export const TIMED_STILL_BYTES = 300_000;

/** Minimum stored full-size stills before the daily estimate uses measured sizes instead of `TIMED_STILL_BYTES`. */
export const TIMED_STILLS_MEASURE_MIN = 20;

/** Mean bytes per full-size still for the daily estimate, and whether it came from stored stills or the fallback. */
type TimedStillsEstimate = { readonly bytesPerStill: number; readonly measured: boolean };

/**
 * Computes the mean bytes per full-size still from a stored count and byte total once at least
 * `TIMED_STILLS_MEASURE_MIN` stills are stored (and bytes > 0); otherwise falls back to `TIMED_STILL_BYTES`.
 */
export function timedStillsEstimate(source: { readonly count: number; readonly bytes: number } | null | undefined): TimedStillsEstimate {
  if (source && source.count >= TIMED_STILLS_MEASURE_MIN && Number.isFinite(source.bytes) && source.bytes > 0) {
    return { bytesPerStill: source.bytes / source.count, measured: true };
  }
  return { bytesPerStill: TIMED_STILL_BYTES, measured: false };
}

/**
 * Picks the daily-size estimate for a Recording row: a camera's own row uses that camera's `/status.timed_stills`
 * entry, while Defaults and presets sum all cameras' entries together.
 */
export function timedStillsEstimateFor(
  kind: Target['kind'],
  cameraEntry: TimedStillsStatus | undefined,
  allEntries: readonly TimedStillsStatus[] | null | undefined,
): TimedStillsEstimate {
  return timedStillsEstimate(kind === 'camera' ? cameraEntry : timedStillsTotals(allEntries));
}

/** Extracts `every_s` from a `timed_stills` policy value (`{ every_s }` or absent for Off = 0). */
export function timedStillsEvery(value: unknown): number {
  if (value && typeof value === 'object' && 'every_s' in value) {
    const every = (value as { every_s?: unknown }).every_s;
    if (typeof every === 'number' && Number.isFinite(every) && every > 0) return every;
  }
  return 0;
}

/** "Off", "Every 10 seconds", "Every 30 seconds", "Every 60 seconds". */
export function timedStillsWords(value: unknown): string {
  const every = typeof value === 'number' ? value : timedStillsEvery(value);
  return every > 0 ? `Every ${every} seconds` : 'Off';
}

/**
 * Estimated space per camera per day at `everyS` seconds ("about 864 MB a day", "about 2.6 GB a day", etc.).
 * Null when off.
 */
export function timedStillsPerDay(everyS: number, bytesPerStill: number = TIMED_STILL_BYTES): string | null {
  if (!Number.isFinite(everyS) || everyS <= 0) return null;
  const bytes = (86_400 / everyS) * bytesPerStill;
  const mb = Math.round(bytes / 1_000_000);
  if (mb >= 1000) {
    const gb = Number((bytes / GB).toFixed(1));
    return `about ${gb} GB a day`;
  }
  return `about ${mb} MB a day`;
}

/** One help line for the Full-size stills row: names the source when measured, or notes real scenes vary otherwise. */
export function timedStillsHelp(
  everyS: number,
  eachCamera: boolean,
  estimate: TimedStillsEstimate = { bytesPerStill: TIMED_STILL_BYTES, measured: false },
): string {
  const perDay = timedStillsPerDay(everyS, estimate.bytesPerStill);
  if (!perDay) return 'Full-size pictures from the main stream on a timer, kept alongside footage.';
  const cap = capital(perDay);
  if (estimate.measured) {
    return `Full-size pictures from the main stream on a timer. ${cap}${eachCamera ? ' for each camera, from the stills kept so far' : ', from this camera’s stills'}.`;
  }
  return `Full-size pictures from the main stream on a timer. ${cap}${eachCamera ? ' for each camera' : ''}; real scenes vary.`;
}

/** Per-camera timed-still figures from `/status.timed_stills` for a camera's Recording group. */
type TimedStillsCameraFigures = { readonly stored: string | null; readonly skipped: string | null };

/** Measurement time (ms) of the `/status` reply a timed-stills entry came from, falling back when no status is in yet. */
export function timedStillsStatusNowMs(status: Pick<Status, 'at_us'> | null | undefined, fallbackUs: number): number {
  return (status?.at_us ?? fallbackUs) / 1000;
}

/**
 * Formats one camera's count, bytes and newest still's time when it has any, and the skipped count only above zero.
 * Returns null when the camera has neither stored stills nor skipped ticks.
 */
export function timedStillsCameraFigures(entry: TimedStillsStatus | undefined, nowMs: number, timeZone: string): TimedStillsCameraFigures | null {
  if (!entry) return null;
  let stored: string | null = null;
  if (entry.count > 0) {
    const parts = [
      `${entry.count.toLocaleString('en-GB')} ${entry.count === 1 ? 'still' : 'stills'}`,
      bytesText(entry.bytes),
    ];
    if (entry.newest_us != null) parts.push(`newest ${formatClock(entry.newest_us / 1000, nowMs, timeZone)}`);
    stored = parts.join(' · ');
  }
  const skipped = entry.skipped > 0
    ? `${entry.skipped.toLocaleString('en-GB')} ${entry.skipped === 1 ? 'still' : 'stills'} skipped`
    : null;
  return stored || skipped ? { stored, skipped } : null;
}

// --- UI limits for new entries ------------------------------------------------------------------------------

/** Before an event: 0 to 20 s; after an event: 0 to 10 min, for new entries only. */
const LIMITS: Readonly<Record<'pre_roll_us' | 'post_roll_us', { readonly max: number; readonly words: string }>> = {
  pre_roll_us: { max: 20_000_000, words: 'Before an event can be 0 to 20 s.' },
  post_roll_us: { max: 600_000_000, words: 'After an event can be 0 to 10 min.' },
};

/**
 * What a number field does with what was typed (in seconds) against the stored value: `keep` when it is the stored
 * value (a valid value outside the limits, set through the API or a backup, stays as it is until someone changes it),
 * `set` with the new value in microseconds when it is within the limits, `refuse` with the limit's words otherwise.
 */
export function entry(key: 'pre_roll_us' | 'post_roll_us', typed: string, stored: unknown):
  | { readonly kind: 'keep' } | { readonly kind: 'set'; readonly us: number } | { readonly kind: 'refuse'; readonly words: string } {
  const text = typed.trim();
  const seconds = Number(text);
  if (text === '' || !Number.isFinite(seconds)) return { kind: 'refuse', words: LIMITS[key].words };
  const us = Math.round(seconds * 1_000_000);
  if (us === stored) return { kind: 'keep' };
  if (us < 0 || us > LIMITS[key].max) return { kind: 'refuse', words: LIMITS[key].words };
  return { kind: 'set', us };
}

// --- Layers and sources -------------------------------------------------------------------------------------

/** What a policy's rows are on: the defaults, one preset, or one camera. */
export type Target = { readonly kind: 'defaults' } | { readonly kind: 'preset'; readonly id: string } | { readonly kind: 'camera'; readonly id: string };

/** The three layers a camera's values come from, as the mirror has them now. */
export type Layers = {
  readonly defaults: Profiles | null;
  readonly preset: { readonly id: string; readonly value: Template } | null;
  readonly camera: Camera | null;
};

export type Origin = 'server' | 'template' | 'camera';
/** One key's value and where it comes from. */
export type Resolved = { readonly value: unknown; readonly source: Origin; readonly presetId?: string };

const leafOf = (list: readonly ReadSetting[] | undefined, key: string) => list?.find((leaf) => leaf.key === key);

/** One stream's key, resolved: the camera's own value, else the preset's, else the defaults'. */
export function resolve(layers: Layers, stream: Stream, key: string): Resolved {
  const own = leafOf(layers.camera?.settings[stream], key);
  if (own) return { value: own.value ?? null, source: 'camera' };
  const preset = layers.preset ? leafOf(layers.preset.value.settings[stream], key) : undefined;
  if (preset && layers.preset) return { value: preset.value ?? null, source: 'template', presetId: layers.preset.id };
  return { value: leafOf(layers.defaults?.[stream], key)?.value ?? null, source: 'server' };
}

/** The layer a target's own values are in. */
export const ownOrigin = (target: Target): Origin => (target.kind === 'defaults' ? 'server' : target.kind === 'preset' ? 'template' : 'camera');

/** A simple row's value: the main stream's, whether the sub stream's differs, and whether the target sets it itself. */
type Simple = { readonly value: unknown; readonly differs: boolean; readonly own: boolean; readonly main: Resolved; readonly sub: Resolved };

export function simple(layers: Layers, target: Target, key: PolicyKey): Simple {
  const main = resolve(layers, 'main', key);
  const sub = resolve(layers, 'sub', key);
  const origin = ownOrigin(target);
  return { value: main.value, differs: !sameValue(main.value, sub.value), own: main.source === origin || sub.source === origin, main, sub };
}

/** A row's value, whether sub differs, and the source beside it: one stream's, or a simple row's. */
export type RowValue = { readonly value: unknown; readonly differs: boolean; readonly source: Resolved };

/**
 * One stream's row shows that stream's value and source. A simple row shows the main stream's value, with "Main stream;
 * sub differs" when sub's value differs, so its source is the main stream's too, whatever sub's is.
 */
export function rowValue(layers: Layers, target: Target, stream: Stream | null, key: PolicyKey): RowValue {
  if (MAIN_ONLY_KEYS.includes(key)) {
    const main = resolve(layers, 'main', key);
    return { value: main.value, differs: false, source: main };
  }
  if (stream) {
    const one = resolve(layers, stream, key);
    return { value: one.value, differs: false, source: one };
  }
  const row = simple(layers, target, key);
  return { value: row.value, differs: row.differs, source: row.main };
}

/**
 * The words of a conflict's current value on a row that writes both streams: the stream that moved is
 * named when only one did, both when the two now differ, and the value alone when they agree.
 */
export function conflictWords(layers: Layers, key: PolicyKey, moved: readonly FieldKey[], words: (value: unknown) => string): string {
  const streams = (['main', 'sub'] as const).filter((stream) => moved.includes(leafKey(stream, key)));
  const main = resolve(layers, 'main', key).value;
  const sub = resolve(layers, 'sub', key).value;
  if (streams.length === 1) return `${words(streams[0] === 'main' ? main : sub)} on the ${streams[0]} stream`;
  if (!sameValue(main, sub)) return `${words(main)} on the main stream and ${words(sub)} on the sub stream`;
  return words(main);
}

/**
 * The words of a Record conflict's current modes: the combined choice ("both around events"), or, when only one
 * stream moved and the combined words would read as the change wanted, that stream's mode by name ("around events on
 * the sub stream"), so the line says what moved.
 */
export function recordWords(layers: Layers, moved: readonly FieldKey[], wanted: string): string {
  const main = resolve(layers, 'main', 'mode').value;
  const sub = resolve(layers, 'sub', 'mode').value;
  const combined = recordChoice(main, sub)?.label.toLowerCase() ?? 'another setting';
  const streams = STREAMS.filter((stream) => moved.includes(leafKey(stream, 'mode')));
  if (streams.length !== 1 || combined !== wanted) return combined;
  const mode = streams[0] === 'main' ? main : sub;
  return `${MODE_CHOICES.find((each) => each.mode === mode)?.label.toLowerCase() ?? 'another setting'} on the ${streams[0]} stream`;
}

/**
 * The words an outcome's line says of a value: a conflict's current value by `theirs`, which knows the fields that
 * moved (the stream to name); every other value, and every other outcome's, by `say`.
 */
export function outcomeWords<T>(outcome: Outcome<T>, say: (value: T) => string, theirs?: (value: T, moved: readonly FieldKey[]) => string): (value: T) => string {
  if (!theirs || outcome.kind !== 'conflict' || !outcome.current) return say;
  const current = outcome.current.value;
  const moved = outcome.moved;
  return (value) => (value === current ? theirs(value, moved) : say(value));
}

/**
 * The source words beside a control: none on the defaults; "Default", "From 4K around events" or own value on a
 * camera; "Default" or own value on a preset.
 */
export function sourceWords(target: Target, resolved: Resolved, presetName: (id: string) => string): { readonly own: boolean; readonly text: string } | null {
  if (target.kind === 'defaults') return null;
  if (resolved.source === ownOrigin(target)) return { own: true, text: target.kind === 'preset' ? 'Set in this preset' : 'Own value' };
  if (resolved.source === 'template' && resolved.presetId) return { own: false, text: `From ${presetName(resolved.presetId)}` };
  return { own: false, text: 'Default' };
}

/** The layers of a target as the mirror has them: a preset alone over the defaults, or a camera with its preset. */
export function layersFor(target: Target, mirror: {
  readonly defaults: Profiles | null;
  readonly presets: ReadonlyMap<string, Template>;
  readonly cameras: ReadonlyMap<string, Camera>;
}): Layers | null {
  if (target.kind === 'defaults') return { defaults: mirror.defaults, preset: null, camera: null };
  if (target.kind === 'preset') {
    const preset = mirror.presets.get(target.id);
    return preset ? { defaults: mirror.defaults, preset: { id: target.id, value: preset }, camera: null } : null;
  }
  const camera = mirror.cameras.get(target.id);
  if (!camera) return null;
  const presetId = camera.template_id ?? null;
  const preset = presetId ? mirror.presets.get(presetId) : undefined;
  return { defaults: mirror.defaults, preset: presetId && preset ? { id: presetId, value: preset } : null, camera };
}

// --- The items a target writes -----------------------------------------------------------------------------------

/** The settings of a target's item value: the defaults item is the profiles itself; a preset and a camera hold them. */
function settingsOf(target: Target, value: unknown): Profiles {
  return target.kind === 'defaults' ? value as Profiles : (value as { settings: Profiles }).settings;
}

function withSettings<T>(target: Target, value: T, settings: Profiles): T {
  return (target.kind === 'defaults' ? settings : { ...(value as object), settings }) as T;
}

/** Fields of a target's item for comparisons: leaves by stream and key (`settings.main.mode`), else by path. */
export function policyFields(target: Target): Fields<unknown> {
  return (value, key) => {
    const leaf = /^settings\.(main|sub)\.(.+)$/.exec(key);
    if (leaf) return leafOf(settingsOf(target, value)[leaf[1] as Stream], leaf[2])?.value;
    return pathField(value, key);
  };
}

/** Sets `key` on `streams`, replacing what the layer had there. */
function setLeaves(settings: Profiles, streams: readonly Stream[], key: string, value: unknown): Profiles {
  const next = { main: [...settings.main], sub: [...settings.sub] };
  for (const stream of streams) next[stream] = [...next[stream].filter((leaf) => leaf.key !== key), { key, value }];
  return next;
}

/** Removes `keys` from `streams` of a sparse layer: those values come from the layer below again. */
function dropLeaves(settings: Profiles, streams: readonly Stream[], keys: readonly string[]): Profiles {
  const next = { main: [...settings.main], sub: [...settings.sub] };
  for (const stream of streams) next[stream] = next[stream].filter((leaf) => !keys.includes(leaf.key));
  return next;
}

/** A row's change: `key` set on `streams` of the target's own layer, in one PUT (`row`: compared field by field, 4.2). */
export function setChange<T>(target: Target, streams: readonly Stream[], key: string, value: unknown): Change<T> {
  return {
    fields: streams.map((stream) => leafKey(stream, key)),
    row: true,
    apply: (item) => withSettings(target, item, setLeaves(settingsOf(target, item), streams, key, value)),
  };
}

/** The Record pop-up's change: both modes in one PUT. */
export function recordChange<T>(target: Target, choice: RecordChoice): Change<T> {
  return {
    fields: [leafKey('main', 'mode'), leafKey('sub', 'mode')],
    row: true,
    apply: (item) => {
      const settings = setLeaves(setLeaves(settingsOf(target, item), ['main'], 'mode', choice.main), ['sub'], 'mode', choice.sub);
      return withSettings(target, item, settings);
    },
  };
}

/** Use default: the target's own value of `keys` on `streams` removed; the row then shows what the layer below gives. */
export function useDefaultChange<T>(target: Target, streams: readonly Stream[], keys: readonly string[]): Change<T> {
  return {
    fields: streams.flatMap((stream) => keys.map((key) => leafKey(stream, key))),
    row: true,
    apply: (item) => withSettings(target, item, dropLeaves(settingsOf(target, item), streams, keys)),
  };
}

/** Settings from: the preset a camera follows, or none for the defaults. */
export function presetChange(presetId: string | null): Change<Camera> {
  return { fields: ['template_id'], apply: (camera) => ({ ...camera, template_id: presetId }) };
}

/** Whether a change to a target's item may shorten retention: a limit, or the preset a camera follows. */
export function touchesLimits(fields: readonly FieldKey[]): boolean {
  return fields.some((field) => field === 'template_id' || LIMIT_KEYS.some((key) => field.endsWith(`.${key}`)));
}

/**
 * Whether a change goes through the retention estimate: one that may shorten retention, a move included, since
 * the stream's limits then apply to the footage it recorded at its destination before.
 */
export function estimated(fields: readonly FieldKey[]): boolean {
  return touchesLimits(fields) || fields.some((field) => field.endsWith('.location_id'));
}

/** The PUT body a target's item value stands for: the defaults' profiles, a preset's name and values, a camera's whole value. */
export function putBody(target: Target, value: unknown): PutProfiles_for_Array_of_Setting | { name: string; settings: PutProfiles_for_Array_of_Setting } | PutCamera {
  if (target.kind === 'defaults') return value as PutProfiles_for_Array_of_Setting;
  if (target.kind === 'preset') {
    const preset = value as Template;
    return { name: preset.name, settings: preset.settings as PutProfiles_for_Array_of_Setting };
  }
  return cameraPut(value as Camera);
}

/** The retention estimate's change for a target's write (api.md, "Retention estimate"). */
export function retentionChange(target: Target, value: unknown, version: number): RetentionChange {
  if (target.kind === 'defaults') return { kind: 'defaults', version, value: putBody(target, value) as PutProfiles_for_Array_of_Setting };
  if (target.kind === 'preset') return { kind: 'preset', id: target.id, version, value: putBody(target, value) as { name: string; settings: PutProfiles_for_Array_of_Setting } };
  return { kind: 'camera', id: target.id, version, value: putBody(target, value) as PutCamera };
}

// --- What a change does to the cameras ---------------------------------------------------------------------------

/** The cameras a change to a target reaches: the camera itself, a preset's followers, or every camera on the defaults' values. */
export type Effect = { readonly cameraId: string; readonly before: Readonly<Record<Stream, Record<PolicyKey, unknown>>>; readonly after: Readonly<Record<Stream, Record<PolicyKey, unknown>>> };

function resolvedAll(layers: Layers): Record<Stream, Record<PolicyKey, unknown>> {
  const out = { main: {}, sub: {} } as Record<Stream, Record<PolicyKey, unknown>>;
  for (const stream of STREAMS) for (const key of POLICY_KEYS) out[stream][key] = resolve(layers, stream, key).value;
  return out;
}

/**
 * Each camera's resolved values before and after a target's item becomes `after`, for the cameras whose values change:
 * what a Stop recording or Change Location sheet lists.
 */
export function effects(target: Target, after: unknown, mirror: {
  readonly defaults: Profiles | null;
  readonly presets: ReadonlyMap<string, Template>;
  readonly cameras: ReadonlyMap<string, Camera>;
}): Effect[] {
  const next = {
    defaults: target.kind === 'defaults' ? after as Profiles : mirror.defaults,
    presets: target.kind === 'preset' ? new Map([...mirror.presets, [target.id, after as Template]]) : mirror.presets,
    cameras: target.kind === 'camera' ? new Map([...mirror.cameras, [target.id, after as Camera]]) : mirror.cameras,
  };
  const out: Effect[] = [];
  for (const id of mirror.cameras.keys()) {
    const now = layersFor({ kind: 'camera', id }, mirror);
    const then = layersFor({ kind: 'camera', id }, next);
    if (!now || !then) continue;
    const before = resolvedAll(now);
    const later = resolvedAll(then);
    if (!sameValue(before, later)) out.push({ cameraId: id, before, after: later });
  }
  return out;
}

const records = (mode: unknown) => mode === 'continuous' || mode === 'incidents';

/** The streams of each camera a change stops recording (to off from recording): the Stop recording sheet. */
export function stopped(changes: readonly Effect[]): { readonly cameraId: string; readonly streams: readonly Stream[] }[] {
  return changes
    .map((change) => ({ cameraId: change.cameraId, streams: STREAMS.filter((s) => records(change.before[s].mode) && !records(change.after[s].mode)) }))
    .filter((each) => each.streams.length > 0);
}

/** One stream a change sends to another location: from the location it records to now, to its new one. */
type StreamMove = { readonly stream: Stream; readonly from: unknown; readonly to: unknown };
export type Move = { readonly cameraId: string; readonly streams: readonly StreamMove[] };

/**
 * The cameras a change sends to another location, each with the streams that move, from each stream's own location to
 * its own destination: the Change Location sheet. A stream that doesn't record after isn't moved.
 */
export function moved(changes: readonly Effect[]): Move[] {
  return changes
    .map((change) => ({
      cameraId: change.cameraId,
      streams: STREAMS.filter((s) => records(change.after[s].mode) && !sameValue(change.before[s].location_id, change.after[s].location_id))
        .map((s) => ({ stream: s, from: change.before[s].location_id, to: change.after[s].location_id })),
    }))
    .filter((move) => move.streams.length > 0);
}

/** "main stream", "sub stream", "main and sub streams". */
export function streamsWords(streams: readonly Stream[]): string {
  return streams.length === 2 ? 'main and sub streams' : `${streams[0]} stream`;
}

/** A camera's own recording and retention values in a short line: "Record: main and sub all the time · Keep footage: 30 days". */
export function ownSummary(camera: Camera, locationName: (id: unknown) => string): string {
  const own = (stream: Stream, key: string) => leafOf(camera.settings[stream], key);
  const parts: string[] = [];
  const mainMode = own('main', 'mode');
  const subMode = own('sub', 'mode');
  if (mainMode || subMode) {
    const choice = mainMode && subMode ? recordChoice(mainMode.value, subMode.value) : undefined;
    parts.push(choice ? `Record: ${choice.label.charAt(0).toLowerCase()}${choice.label.slice(1)}`
      : `Record: ${mainMode ? `main ${modeWords(mainMode.value)}` : ''}${mainMode && subMode ? ', ' : ''}${subMode ? `sub ${modeWords(subMode.value)}` : ''}`);
  }
  const timed = own('main', 'timed_stills');
  if (timed) parts.push(`Full-size stills: ${timedStillsWords(timed.value).toLowerCase()}`);
  const say: Record<string, [string, (value: unknown) => string]> = {
    pre_roll_us: ['Before an event', durationWords],
    post_roll_us: ['After an event', durationWords],
    max_age_us: ['Keep footage', keepWords],
    max_bytes: ['Use at most', sizeWords],
    location_id: ['Save to', locationName],
  };
  for (const [key, [title, words]] of Object.entries(say)) {
    const main = own('main', key);
    const sub = own('sub', key);
    if (!main && !sub) continue;
    const value = (main ?? sub)!.value;
    parts.push(`${title}: ${words(value)}${main && sub && !sameValue(main.value, sub.value) ? ' (main)' : !main ? ' (sub)' : !sub ? ' (main)' : ''}`);
  }
  return parts.join(' · ');
}

/** A stream's mode in a few words. */
function modeWords(mode: unknown): string {
  return mode === 'continuous' ? 'all the time' : mode === 'incidents' ? 'around events' : mode === 'off' ? 'off' : 'not set';
}

/** Whether a camera has its own recording or retention values: the Recording page's last group lists it. */
export function hasOwnRecording(camera: Camera): boolean {
  return STREAMS.some((stream) => camera.settings[stream].some((leaf) => (POLICY_KEYS as readonly string[]).includes(leaf.key)));
}

/** What a preset sets, in a short line: "Main around events · Keep footage 14 days". */
export function presetSummary(preset: Template, locationName: (id: unknown) => string): string {
  const own = (stream: Stream, key: string) => leafOf(preset.settings[stream], key);
  const parts: string[] = [];
  const mainMode = own('main', 'mode');
  const subMode = own('sub', 'mode');
  if (mainMode && subMode) {
    const choice = recordChoice(mainMode.value, subMode.value);
    if (choice) parts.push(choice.label);
  } else if (mainMode) parts.push(`Main ${modeWords(mainMode.value)}`);
  else if (subMode) parts.push(`Sub ${modeWords(subMode.value)}`);
  const timed = own('main', 'timed_stills');
  if (timed) parts.push(`Full-size stills ${timedStillsWords(timed.value).toLowerCase()}`);
  const say: Record<string, [string, (value: unknown) => string]> = {
    pre_roll_us: ['Before an event', durationWords],
    post_roll_us: ['After an event', durationWords],
    max_age_us: ['Keep footage', keepWords],
    max_bytes: ['Use at most', sizeWords],
    location_id: ['Save to', locationName],
  };
  for (const [key, [title, words]] of Object.entries(say)) {
    const leaf = own('main', key) ?? own('sub', key);
    if (leaf) parts.push(`${title} ${words(leaf.value)}`);
  }
  const codec = own('main', 'codec') ?? own('sub', 'codec');
  if (codec?.value) parts.push(codec.value === 'hevc' ? 'H.265' : 'H.264');
  return parts.length ? parts.join(' · ') : 'Sets nothing yet';
}
