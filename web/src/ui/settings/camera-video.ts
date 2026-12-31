// A camera's Camera video group, as plain functions: what each
// stream is known to be and where each figure came from, the plan sheet's request and its review, the map from every
// plan code the server can give to Applied, Undone, Not sent and Not known, and the change that saves applied values
// as the camera's own. Nothing here asks the server; `video-plan-run.ts` does, through the save engine.
//
// Where a value comes from:
// - **Seen in the stream**: what health measures in the stream now (`StreamHealth.probe`: codec, picture size, frame
//   rate, bitrate, how often a key picture comes).
// - **Read from the camera**: only what a plan this page made has read back (a preview's `current`, or the values an
//   Applied or Undone outcome verified), with when it was read.
// - **Not known**: everything else. A value is never made up from what is wanted (defaults, a preset, the camera's own
//   policy values): those are only wishes, and never reach the camera by themselves.
import type { Camera, FieldPreview, Item_for_VideoPlan, PlanState, Probe, Profile, ReadSetting, Setting, VideoOutcome } from '../../lib/sw/api';
import { bitrateText, codecName, keyEveryText } from './camera-facts';
import { sameValue, type Change, type FieldKey } from './engine';
import { leafKey } from './fields';
import { capital, namesText } from '../words';

/** The camera video keys of a stream's policy, in the order the group and the sheet list them. */
const VIDEO_KEYS = [
  'codec', 'width', 'height', 'fps', 'bitrate_bps', 'bitrate_mode', 'quality', 'key_interval_frames', 'smart_codec',
  'osd_clock', 'osd_title', 'time_server',
] as const;
type VideoKey = (typeof VIDEO_KEYS)[number];

/** What the group and the sheet call each setting, with width and height as one picture size. */
export type VideoField = 'codec' | 'size' | 'fps' | 'bitrate_bps' | 'bitrate_mode' | 'quality' | 'key_interval_frames'
  | 'smart_codec' | 'osd_clock' | 'osd_title' | 'time_server';
export const VIDEO_FIELDS: readonly VideoField[] = [
  'codec', 'size', 'fps', 'bitrate_bps', 'bitrate_mode', 'quality', 'key_interval_frames', 'smart_codec', 'osd_clock',
  'osd_title', 'time_server',
];

/** Each setting's name, in a sentence ("bitrate limit") and as a row title ("Bitrate limit"). */
export const FIELD_NAMES: Readonly<Record<VideoField, string>> = {
  codec: 'codec',
  size: 'picture size',
  fps: 'frame rate',
  bitrate_bps: 'bitrate limit',
  bitrate_mode: 'bitrate control',
  quality: 'quality',
  key_interval_frames: 'key picture interval',
  smart_codec: 'smart codec',
  osd_clock: 'clock the camera adds',
  osd_title: 'name the camera adds',
  time_server: 'time server',
};

export const fieldTitle = (field: VideoField) => capital(FIELD_NAMES[field]);

/** The policy keys a field writes. */
export const fieldKeys = (field: VideoField): readonly VideoKey[] => (field === 'size' ? ['width', 'height'] : [field]);

/** The field a contract key belongs to; null for a key the group doesn't show (`time_server_enabled`). */
function fieldOf(key: string): VideoField | null {
  if (key === 'width' || key === 'height') return 'size';
  return (VIDEO_FIELDS as readonly string[]).includes(key) ? (key as VideoField) : null;
}

/** A field's value as a person reads it: "H.265", "1920×1080", "20 fps", "3 Mbit/s", "on". Null when it has none. */
export function valueText(field: VideoField, value: unknown): string | null {
  if (value === null || value === undefined) return null;
  switch (field) {
    case 'codec':
      return typeof value === 'string' ? codecName(value) : null;
    case 'size': {
      const size = value as { width?: unknown; height?: unknown };
      return typeof size.width === 'number' && typeof size.height === 'number' ? `${size.width}×${size.height}` : null;
    }
    case 'fps':
      return typeof value === 'number' ? `${Math.round(value * 100) / 100} fps` : null;
    case 'bitrate_bps':
      return typeof value === 'number' ? bitrateText(value) : null;
    case 'bitrate_mode':
      return value === 'cbr' ? 'constant (CBR)' : value === 'vbr' ? 'variable (VBR)' : String(value);
    case 'quality':
      return typeof value === 'number' ? `level ${value}` : null;
    case 'key_interval_frames':
      return typeof value === 'number' ? `every ${value} ${value === 1 ? 'picture' : 'pictures'}` : null;
    case 'smart_codec':
    case 'osd_clock':
    case 'osd_title':
      return typeof value === 'boolean' ? (value ? 'on' : 'off') : null;
    case 'time_server':
      return typeof value === 'string' ? value : null;
  }
}

/** A number exactly as it is, its whole part grouped: "1,024,000", "10.0000001". */
const rawNumber = (value: number) => {
  const [whole, part] = String(value).split('.');
  const grouped = /^-?\d+$/.test(whole) ? Number(whole).toLocaleString('en-GB') : whole;
  return part === undefined ? grouped : `${grouped}.${part}`;
};

/** A value written out exactly, the raw number with its unit and no rounding: "1,024,000 bit/s", "10.0000001 fps". */
function exactText(field: VideoField, value: unknown): string {
  if (field === 'bitrate_bps' && typeof value === 'number') return `${rawNumber(value)} bit/s`;
  if (field === 'fps' && typeof value === 'number') return `${rawNumber(value)} fps`;
  if (field === 'codec' || field === 'bitrate_mode') return JSON.stringify(value);
  return valueText(field, value) ?? JSON.stringify(value);
}

/**
 * Two values shown side by side (the plan sheet's columns, the own-value review's Now and Yours): in their plain words,
 * unless those read alike while the raw values differ; then both are written out exactly.
 */
export function sideBySide(field: VideoField, a: unknown, b: unknown): [string, string] {
  const [plainA, plainB] = [valueText(field, a) ?? JSON.stringify(a), valueText(field, b) ?? JSON.stringify(b)];
  if (plainA !== plainB || sameValue(a, b)) return [plainA, plainB];
  return [exactText(field, a), exactText(field, b)];
}

/** The leaves of a list as one value per field (width and height as a size; a size needs both). */
export function fieldValues(leaves: readonly ReadSetting[]): Map<VideoField, unknown> {
  const out = new Map<VideoField, unknown>();
  const at = (key: string) => leaves.find((leaf) => leaf.key === key);
  for (const field of VIDEO_FIELDS) {
    if (field === 'size') {
      const width = at('width')?.value;
      const height = at('height')?.value;
      if (typeof width === 'number' && typeof height === 'number') out.set('size', { width, height });
      continue;
    }
    const leaf = at(field);
    if (leaf && leaf.value !== null && leaf.value !== undefined) out.set(field, leaf.value);
  }
  return out;
}

// --- What the group shows ---------------------------------------------------------------------------------------

/** One figure the stream shows, in the order the mockup gives them. */
export type SeenFact = { readonly key: 'codec' | 'size' | 'fps' | 'bitrate' | 'key_interval'; readonly text: string };

/**
 * What health measures in a stream (`StreamHealth.probe`), as the group's "Seen in the stream" figures: codec, picture
 * size, frame rate, about how fast it runs, and how often a key picture comes. Empty when nothing is measured. The
 * bitrate is a measure, not the camera's limit, so it says "about".
 */
export function seenFacts(probe: Probe | null | undefined): SeenFact[] {
  if (!probe) return [];
  const out: SeenFact[] = [];
  const codec = codecName(probe.codec);
  if (codec) out.push({ key: 'codec', text: codec });
  if (probe.width && probe.height) out.push({ key: 'size', text: `${probe.width}×${probe.height}` });
  if (probe.fps) out.push({ key: 'fps', text: `${Math.round(probe.fps * 10) / 10} fps` });
  if (probe.bitrate_bps) out.push({ key: 'bitrate', text: `about ${bitrateText(probe.bitrate_bps)}` });
  if (probe.median_key_interval_us) out.push({ key: 'key_interval', text: `a key picture ${keyEveryText(probe.median_key_interval_us)}` });
  return out;
}

/** One value a plan read back from the camera, and when it was read. */
type ReadValue = { readonly value: unknown; readonly at: number };
/** What plans read back from the camera for one stream: each value with its own time. */
export type ReadBack = ReadonlyMap<VideoField, ReadValue>;
export type ReadBacks = Partial<Record<Profile, ReadBack>>;

/** Values of the camera itself rather than of a stream: read on one stream, they are known for both. */
const CAMERA_WIDE: ReadonlySet<VideoField> = new Set(['time_server']);
const STREAM_PAIR: Readonly<Record<Profile, Profile>> = { main: 'sub', sub: 'main' };

/** `known` with `values`, read at `at`, on `stream`: the other values keep their own times; a camera-wide one goes to both streams. */
export function withRead(known: ReadBacks, stream: Profile, values: ReadonlyMap<VideoField, unknown>, at: number): ReadBacks {
  const mine = new Map(known[stream] ?? []);
  const theirs = new Map(known[STREAM_PAIR[stream]] ?? []);
  for (const [field, value] of values) {
    mine.set(field, { value, at });
    if (CAMERA_WIDE.has(field)) theirs.set(field, { value, at });
  }
  return { ...known, [stream]: mine, [STREAM_PAIR[stream]]: theirs.size ? theirs : known[STREAM_PAIR[stream]] };
}

/** `known` without `fields` on `stream` (no longer known what the camera has); a camera-wide one goes from both. */
export function withoutRead(known: ReadBacks, stream: Profile, fields: Iterable<VideoField>): ReadBacks {
  const out: ReadBacks = { ...known };
  for (const field of fields) {
    for (const each of CAMERA_WIDE.has(field) ? [stream, STREAM_PAIR[stream]] : [stream]) {
      const values = out[each];
      if (!values?.has(field)) continue;
      const left = new Map(values);
      left.delete(field);
      out[each] = left.size ? left : undefined;
    }
  }
  return out;
}

/**
 * The read-back line: "Read from the camera at 10:00: bitrate limit 2 Mbit/s; at 10:05: frame rate 15 fps." Values
 * read at the same time (as `time` words it) are grouped; earliest first. Null when nothing was read.
 */
export function readWords(read: ReadBack, time: (at: number) => string): string | null {
  const groups = new Map<string, { at: number; values: Map<VideoField, unknown> }>();
  for (const field of VIDEO_FIELDS) {
    const each = read.get(field);
    if (!each || valueText(field, each.value) === null) continue;
    const words = time(each.at);
    const group = groups.get(words) ?? { at: each.at, values: new Map() };
    group.at = Math.min(group.at, each.at);
    group.values.set(field, each.value);
    groups.set(words, group);
  }
  if (!groups.size) return null;
  const parts = [...groups].sort((a, b) => a[1].at - b[1].at).map(([words, group]) => `at ${words}: ${valuesWords(group.values)}`);
  return `Read from the camera ${parts.join('; ')}.`;
}

/** The fields whose camera values the stream can't show: everything a probe doesn't measure. */
const STREAM_SHOWS: ReadonlySet<VideoField> = new Set(['codec', 'size', 'fps']);

/**
 * The fields of a stream the group says are not known: those neither seen in the stream nor read from the camera. The
 * measured bitrate is not the camera's limit, so the limit stays not known until a plan reads it.
 */
export function unknownFields(seen: readonly SeenFact[], read: ReadBack | null): VideoField[] {
  const shown = new Set(seen.map((fact) => fact.key));
  return VIDEO_FIELDS.filter((field) => {
    if (read?.has(field)) return false;
    return !(STREAM_SHOWS.has(field) && shown.has(field as SeenFact['key']));
  });
}

/** "Bitrate limit, quality and the rest" or "Bitrate limit and quality": the not-known fields in a sentence. */
export function unknownWords(fields: readonly VideoField[]): string {
  const names = fields.map((field) => FIELD_NAMES[field]);
  return capital(names.length > 3 ? `${names[0]}, ${names[1]} and the rest` : namesText(names));
}

type From = 'own' | 'preset' | 'default';

/**
 * A wanted value of the camera's policy and where it was set: the camera's own, a preset, or the defaults. A size
 * whose width and height were set in different places has `parts` saying where each was.
 */
export type Wanted = {
  readonly field: VideoField;
  readonly text: string;
  readonly from: From;
  readonly parts?: { readonly width: From; readonly height: From };
};

/** The wanted values of a stream from its set policy leaves (each with where it was set), width and height as a size. */
export function wantedValues(leaves: readonly { readonly key: string; readonly value: unknown; readonly from: From }[]): Wanted[] {
  const values = fieldValues(leaves.map(({ key, value }) => ({ key, value })));
  return [...values].flatMap(([field, value]): Wanted[] => {
    const text = valueText(field, value);
    if (!text) return [];
    if (field !== 'size') return [{ field, text, from: leaves.find((leaf) => leaf.key === field)?.from ?? 'default' }];
    const width = leaves.find((leaf) => leaf.key === 'width')?.from ?? 'default';
    const height = leaves.find((leaf) => leaf.key === 'height')?.from ?? 'default';
    return [width === height ? { field, text, from: width } : { field, text, from: width, parts: { width, height } }];
  });
}

const WANTED_FROM: Readonly<Record<From, string>> = { own: 'as this camera’s own values', preset: 'from its preset', default: 'from Defaults' };
const PART_FROM: Readonly<Record<From, string>> = { own: 'as this camera’s own value', preset: 'from its preset', default: 'from Defaults' };

/**
 * The wanted values in a sentence, grouped by where they were set: "Wanted, as this camera's own values: bitrate limit
 * 3 Mbit/s; from Defaults: time server pool.example." Empty when none is set.
 */
export function wantedWords(wanted: readonly Wanted[]): string {
  const whole = wanted.filter((each) => !each.parts);
  const parts = (['own', 'preset', 'default'] as const).flatMap((from) => {
    const these = whole.filter((each) => each.from === from);
    return these.length ? [`${WANTED_FROM[from]}: ${these.map((each) => `${FIELD_NAMES[each.field]} ${each.text}`).join(', ')}`] : [];
  });
  // A size set in two places names both.
  for (const each of wanted) {
    if (each.parts) parts.push(`${FIELD_NAMES[each.field]} ${each.text}, its width ${PART_FROM[each.parts.width]} and its height ${PART_FROM[each.parts.height]}`);
  }
  return parts.length ? `Wanted, ${parts.join('; ')}.` : '';
}

// --- The plan sheet ---------------------------------------------------------------------------------------------

/** What the person typed or chose for each field; empty or `keep` leaves the camera's value as it is. */
export type Draft = {
  codec: '' | 'avc' | 'hevc';
  width: string;
  height: string;
  fps: string;
  /** Mbit/s, as typed. */
  bitrate: string;
  bitrate_mode: '' | 'cbr' | 'vbr';
  quality: string;
  key_interval_frames: string;
  smart_codec: '' | 'on' | 'off';
  osd_clock: '' | 'on' | 'off';
  osd_title: '' | 'on' | 'off';
  time_server: string;
};

export const emptyDraft = (): Draft => ({
  codec: '', width: '', height: '', fps: '', bitrate: '', bitrate_mode: '', quality: '', key_interval_frames: '',
  smart_codec: '', osd_clock: '', osd_title: '', time_server: '',
});

const TIME_SERVER = /^[A-Za-z0-9.:-]{1,253}$/;
const integer = (text: string) => (/^\d+$/.test(text.trim()) ? Number(text.trim()) : NaN);
const decimal = (text: string) => (/^\d+(\.\d+)?$/.test(text.trim()) ? Number(text.trim()) : NaN);
const flag = (value: '' | 'on' | 'off') => (value === '' ? undefined : value === 'on');

/**
 * The draft as a plan's settings (1.3's valid values), or the problems that keep it from being previewed, by field.
 * Width and height go together. Nothing chosen is a problem too: a plan names at least one value.
 */
export function draftSettings(draft: Draft): { readonly settings: Setting[]; readonly problems: Partial<Record<VideoField, string>> } {
  const settings: Setting[] = [];
  const problems: Partial<Record<VideoField, string>> = {};
  if (draft.codec) settings.push({ key: 'codec', value: draft.codec });
  const width = draft.width.trim();
  const height = draft.height.trim();
  if (width || height) {
    const w = integer(width);
    const h = integer(height);
    if (!(w >= 1 && w <= 65_535 && h >= 1 && h <= 65_535)) problems.size = 'Both sides, 1 to 65,535 pixels.';
    else settings.push({ key: 'width', value: w }, { key: 'height', value: h });
  }
  if (draft.fps.trim()) {
    const fps = decimal(draft.fps);
    if (!(fps > 0 && fps <= 1000)) problems.fps = 'A number of pictures a second above 0.';
    else settings.push({ key: 'fps', value: fps });
  }
  if (draft.bitrate.trim()) {
    const mbps = decimal(draft.bitrate);
    const bps = Math.round(mbps * 1_000_000);
    if (!(bps >= 1_000 && bps <= 1_000_000_000)) problems.bitrate_bps = 'Megabits a second, such as 4 or 0.5.';
    else settings.push({ key: 'bitrate_bps', value: bps });
  }
  if (draft.bitrate_mode) settings.push({ key: 'bitrate_mode', value: draft.bitrate_mode });
  if (draft.quality.trim()) {
    const quality = integer(draft.quality);
    if (!(quality >= 0 && quality <= 65_535)) problems.quality = 'The camera’s own level, 0 to 65,535.';
    else settings.push({ key: 'quality', value: quality });
  }
  if (draft.key_interval_frames.trim()) {
    const frames = integer(draft.key_interval_frames);
    if (!(frames >= 1 && frames <= 65_535)) problems.key_interval_frames = 'A number of pictures, 1 or more.';
    else settings.push({ key: 'key_interval_frames', value: frames });
  }
  for (const key of ['smart_codec', 'osd_clock', 'osd_title'] as const) {
    const value = flag(draft[key]);
    if (value !== undefined) settings.push({ key, value });
  }
  if (draft.time_server.trim()) {
    const server = draft.time_server.trim();
    if (!TIME_SERVER.test(server)) problems.time_server = 'Letters, digits, dots, colons and dashes only.';
    else settings.push({ key: 'time_server', value: server });
  }
  return { settings, problems };
}

/**
 * One row of the plan's review: the value asked for, the camera's read-back, and whether the camera supports it. `key`
 * is the field (width and height as one size), or the plan's own key for a field this page has no name for.
 */
type PlanRow = {
  readonly key: string;
  /** In a sentence ("bitrate limit") and as the row's title ("Bitrate limit"). */
  readonly name: string;
  readonly title: string;
  readonly wanted: string;
  /** The camera's read-back, or null when the plan couldn't read it ("not known"). */
  readonly now: string | null;
  readonly supported: boolean;
  /** Already what the camera has: applying changes nothing for this row. */
  readonly same: boolean;
};

/**
 * Fields the server's planner adds to a plan by itself, with their names: setting a time server on a camera whose
 * clock doesn't use one turns that on (`crates/sw-camera/src/plan.rs`). They are camera changes, so the sheet shows them,
 * but they aren't policy leaves: they are never saved as the camera's own.
 */
const PLAN_EXTRAS: ReadonlyMap<string, { readonly name: string; readonly text: (value: unknown) => string | null }> = new Map([
  ['time_server_enabled', { name: 'clock set from the time server', text: (value: unknown) => (typeof value === 'boolean' ? (value ? 'on' : 'off') : null) }],
]);

/**
 * The plan's rows for one camera: every field it carries, width and height as one size, then the
 * server's own additions, then any key this page doesn't know, by its raw key with its values as the server gave them.
 * Never a field left out: the sheet shows every change the camera will get.
 */
export function planRows(fields: readonly FieldPreview[]): PlanRow[] {
  const rows: PlanRow[] = [];
  const requested = fieldValues(fields.map((field) => field.requested));
  const current = fieldValues(fields.flatMap((field) => (field.current ? [field.current] : [])));
  for (const field of VIDEO_FIELDS) {
    if (!requested.has(field)) continue;
    const keys = fieldKeys(field);
    const own = fields.filter((each) => keys.includes(each.requested.key as VideoKey));
    const want = requested.get(field);
    const had = current.get(field);
    // Same means the raw values are equal; two different values that read alike are written out
    // in full ("1.024 Mbit/s" and "1 Mbit/s").
    const same = current.has(field) && sameValue(had, want);
    const [wanted, now] = current.has(field) ? sideBySide(field, want, had) : [valueText(field, want) ?? '', null];
    rows.push({ key: field, name: FIELD_NAMES[field], title: fieldTitle(field), wanted, now, supported: own.every((each) => each.supported), same });
  }
  // Every other field: one a size needs both sides of but has one, an addition of the server's, or an unknown key.
  const shown = new Set(rows.flatMap((row) => (fieldOf(row.key) ? fieldKeys(row.key as VideoField) : [])));
  const others = fields.filter((each) => !shown.has(each.requested.key as VideoKey));
  const extras = [...others].sort((a, b) => Number(!PLAN_EXTRAS.has(a.requested.key)) - Number(!PLAN_EXTRAS.has(b.requested.key)));
  for (const each of extras) {
    const key = each.requested.key;
    // A map, so only its own keys are found: a key such as `constructor` shows by its raw key.
    const extra = PLAN_EXTRAS.get(key);
    const field = fieldOf(key);
    const text = (value: unknown) => extra?.text(value) ?? (field && field !== 'size' ? valueText(field, value) : null) ?? JSON.stringify(value) ?? 'none';
    const name = extra?.name ?? (field && field !== 'size' ? FIELD_NAMES[field] : key);
    const has = each.current !== null && each.current !== undefined;
    rows.push({
      key, name, title: extra || (field && field !== 'size') ? capital(name) : key,
      wanted: text(each.requested.value), now: has ? text(each.current!.value) : null, supported: each.supported,
      same: has && sameValue(each.current!.value, each.requested.value),
    });
  }
  return rows;
}

/** A plan's rows in words, for the verified outcome: "bitrate limit 3 Mbit/s, clock set from the time server on". */
function rowsWords(rows: readonly PlanRow[]): string {
  return rows.map((row) => `${row.name} ${row.wanted}`).join(', ');
}

/** "32.4 GB" in the units people use for footage. */
export function bytesText(bytes: number): string {
  const units = ['bytes', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit++;
  }
  const rounded = value >= 100 || unit === 0 ? Math.round(value) : Math.round(value * 10) / 10;
  return `${rounded.toLocaleString('en-GB')} ${units[unit]}`;
}

/**
 * The plan's saving estimate in words, only when the plan has one (an after figure); with the before figure when it
 * has that too. Null when the plan has no estimate: then nothing is said about space.
 */
export function estimateText(outcome: Pick<VideoOutcome, 'before_daily_bytes' | 'after_daily_bytes'>): string | null {
  const after = outcome.after_daily_bytes;
  if (after === null || after === undefined) return null;
  const before = outcome.before_daily_bytes;
  if (before === null || before === undefined) return `At these values this stream takes about ${bytesText(after)} a day.`;
  if (after === before) return `About ${bytesText(after)} a day, as now.`;
  return `About ${bytesText(after)} a day, ${after < before ? 'down' : 'up'} from ${bytesText(before)}.`;
}

/** The plan's warnings a person needs before Apply, in words. Unknown codes are left out of the words. */
const WARNING_WORDS: Readonly<Record<string, string>> = {
  camera_restarts_stream: 'The camera restarts its own video for this change. The server connects again, which leaves a short gap in footage.',
};

/** Why a preview couldn't read the camera (a failed outcome's warning), in words. */
const PREVIEW_FAILURES: Readonly<Record<string, string>> = {
  no_management_address: 'This camera has no management address, so the server can’t read or change its settings. Add one in Connection.',
  no_credential: 'This camera has no login, so the server can’t read its settings. Choose one in Connection.',
  stream_not_configured: 'This stream has no address, so there is nothing to change. Add one in Connection.',
  login_refused: 'The camera refused the login.',
  login_suspended: 'The server has stopped using this login after the camera refused it. Check the login in Connection.',
  login_wait_timed_out: 'The camera’s login was busy. Try again in a moment.',
  login_outcome_unknown: 'The server couldn’t tell whether the camera took the login.',
  no_usable_credential: 'The server has no login this camera takes.',
  camera_unavailable: 'The camera didn’t answer.',
  stream_not_found: 'The camera doesn’t list this stream’s address.',
  unsupported_camera: 'The server can’t change this camera’s settings.',
  camera_error: 'The camera gave an answer the server couldn’t read.',
};

/** What the sheet can do with a preview's outcome for this camera. */
export type PlanReview =
  | { readonly kind: 'ready'; readonly rows: PlanRow[]; readonly estimate: string | null; readonly warnings: string[] }
  | { readonly kind: 'unsupported'; readonly rows: PlanRow[]; readonly estimate: string | null; readonly warnings: string[] }
  | { readonly kind: 'failed'; readonly rows: PlanRow[]; readonly reason: string };

/** The review of a fresh preview for `cameraId`: ready to apply, a value the camera doesn't support, or not read. */
export function planReview(plan: Item_for_VideoPlan, cameraId: string): PlanReview {
  const outcome = plan.value.outcomes.find((each) => each.camera_id === cameraId);
  if (!outcome) return { kind: 'failed', rows: [], reason: PREVIEW_FAILURES.camera_error };
  const rows = planRows(outcome.fields ?? []);
  const warnings = outcome.warnings.flatMap((code) => (WARNING_WORDS[code] ? [WARNING_WORDS[code]] : []));
  if (outcome.state === 'ready') return { kind: 'ready', rows, estimate: estimateText(outcome), warnings };
  if (outcome.state === 'unsupported') return { kind: 'unsupported', rows, estimate: estimateText(outcome), warnings };
  const code = outcome.warnings.find((each) => PREVIEW_FAILURES[each]);
  return { kind: 'failed', rows, reason: code ? PREVIEW_FAILURES[code] : PREVIEW_FAILURES.camera_error };
}

/** The camera's read-back in a preview's fields, as values by field (for "Read from the camera"). */
export function previewReadBack(plan: Item_for_VideoPlan, cameraId: string): Map<VideoField, unknown> {
  const outcome = plan.value.outcomes.find((each) => each.camera_id === cameraId);
  return fieldValues((outcome?.fields ?? []).flatMap((field) => (field.current ? [field.current] : [])));
}

// --- Outcomes ---------------------------------------------------------------------------------------------------

/** The four outcomes a person is told. */
type OutcomeKind = 'applied' | 'undone' | 'not-sent' | 'not-known';

/**
 * Every code the server can give an apply, and which outcome it is. A plan state is a target's final state in the
 * plan (`PlanState`, after the job is `complete` or `failed`); an HTTP code is the apply's own answer; `client:` codes are
 * what the client itself saw. Kept as one table, which the tests read too.
 */
export const OUTCOME_OF: Readonly<Record<string, OutcomeKind>> = {
  // A target's final state.
  'state:verified': 'applied',
  'state:restored': 'undone',
  'state:failed': 'not-sent',
  'state:stale': 'not-sent',
  'state:unsupported': 'not-sent',
  // The job ended without reaching this target (an apply that couldn't start): nothing was written.
  'state:ready': 'not-sent',
  'state:rollback_failed': 'not-known',
  // The job ended while this target was being changed: the server can't say what the camera has.
  'state:applying': 'not-known',
  // The apply's own answer, before anything reached a camera.
  'http:409:stale_plan': 'not-sent',
  'http:410:expired': 'not-sent',
  'http:409:plan_consumed': 'not-sent',
  'http:422:unsupported_feature': 'not-sent',
  'http:409:conflict': 'not-sent',
  // To the first send; a 404 to a same-key replay can't say whether the first ran: `client:unclear`.
  'http:404:not_found': 'not-sent',
  'http:409:camera_disabled': 'not-sent',
  'http:429:rate_limited': 'not-sent',
  'http:other': 'not-sent',
  // No answer to the apply, even asked again with its key; or the plan's end never seen.
  'client:unclear': 'not-known',
  'client:plan_gone': 'not-known',
  'client:no_end': 'not-known',
};

/** What the group's line for an apply says: its outcome, the sentence after it, and the action it offers. */
export type OutcomeLine = {
  readonly kind: OutcomeKind;
  readonly code: string;
  readonly text: string;
  /** "Preview Again": the camera changed, or the preview went stale or was used; never applied by itself. */
  readonly again?: boolean;
};

/** The word each outcome's line starts with. */
export const HEAD: Readonly<Record<OutcomeKind, string>> = {
  applied: 'Applied.',
  undone: 'Undone.',
  'not-sent': 'Not sent.',
  'not-known': 'Not known.',
};

/** Why a target that failed before writing failed, from its warnings, in words. */
function failedReason(warnings: readonly string[]): string {
  if (warnings.includes('camera_settings_changed')) return 'The camera’s settings changed after the preview, so nothing was written.';
  if (warnings.includes('expired')) return 'The preview was more than five minutes old, so nothing was written.';
  if (warnings.some((warning) => warning.startsWith('refused:'))) return 'The camera refused the change, so it is as it was.';
  if (warnings.includes('login_suspended')) return 'The server has stopped using this login after the camera refused it, so nothing was written.';
  const known = warnings.find((warning) => PREVIEW_FAILURES[warning]);
  if (known) return `${PREVIEW_FAILURES[known]} Nothing was written.`;
  return 'The server couldn’t reach the camera before writing, so nothing was written.';
}

/** The values a list of read-backs names, in words: "bitrate limit 3 Mbit/s, frame rate 15 fps". */
export function valuesWords(values: ReadonlyMap<VideoField, unknown>): string {
  return VIDEO_FIELDS.flatMap((field) => {
    if (!values.has(field)) return [];
    const text = valueText(field, values.get(field));
    return text ? [`${FIELD_NAMES[field]} ${text}`] : [];
  }).join(', ');
}

/**
 * The line for a target's final state in a finished plan. `requested` is what the plan asked for; `before` the
 * camera's read-back in the preview (what an Undone camera was put back to).
 */
export function stateLine(outcome: Pick<VideoOutcome, 'state' | 'warnings'> & Pick<Partial<VideoOutcome>, 'fields'>, requested: ReadonlyMap<VideoField, unknown>,
  before: ReadonlyMap<VideoField, unknown>): OutcomeLine {
  const state: PlanState = outcome.state;
  const code = `state:${state}`;
  const kind = OUTCOME_OF[code] ?? 'not-known';
  const head = HEAD[kind];
  switch (state) {
    case 'verified': {
      // Every change the plan made, the server's own additions included.
      const words = outcome.fields?.length ? rowsWords(planRows(outcome.fields)) : valuesWords(requested);
      return { kind, code, text: `${head} The camera has ${words}: the server read it back and checked a fresh sample of its video.` };
    }
    case 'restored': {
      const back = valuesWords(before);
      return { kind, code, text: `${head} The camera couldn’t be checked with the new values, so the server put it back${back ? ` to ${back}` : ''} and checked that.` };
    }
    case 'stale':
      return { kind, code, text: `${head} The camera’s settings changed after the preview, so nothing was written.`, again: true };
    case 'unsupported':
      return { kind, code, text: `${head} The camera doesn’t support one of the values, so nothing was written.` };
    case 'failed':
    case 'ready':
      return { kind, code, text: `${head} ${failedReason(outcome.warnings)}`, again: outcome.warnings.includes('camera_settings_changed') || outcome.warnings.includes('expired') };
    case 'rollback_failed':
      return { kind, code, text: `${head} The server couldn’t check what the camera has after writing to it, or after putting it back. Change… reads the camera again.` };
    case 'applying':
      return { kind, code, text: `${head} The server stopped before it could check the camera. Change… reads the camera again.` };
    default:
      // A state this version doesn't know: never taken for any other outcome.
      return {
        kind: 'not-known', code,
        text: `${HEAD['not-known']} The server ended with “${String(state)}”, which this page doesn’t know. Change… reads the camera again.`,
      };
  }
}

/** The line for an apply the server answered with an error before touching a camera. */
export function refusalLine(status: number, code: string): OutcomeLine {
  const key = `http:${status}:${code}`;
  const known = key in OUTCOME_OF ? key : 'http:other';
  const head = HEAD['not-sent'];
  const text = ((): { text: string; again?: boolean } => {
    switch (key) {
      case 'http:409:stale_plan':
        return { text: 'The camera or its settings changed after the preview, so nothing was sent.', again: true };
      case 'http:410:expired':
        return { text: 'The preview was more than five minutes old, so nothing was sent.', again: true };
      case 'http:409:plan_consumed':
        return { text: 'This preview was already applied by another request, so this one sent nothing. Preview again to see the camera as it is now.', again: true };
      case 'http:422:unsupported_feature':
        return { text: 'The camera doesn’t support one of the values, so nothing was sent.' };
      case 'http:409:conflict':
        return { text: 'The preview couldn’t read the camera, so there was nothing to send.', again: true };
      case 'http:404:not_found':
        return { text: 'The server no longer has this preview, so nothing was sent.', again: true };
      case 'http:409:camera_disabled':
        return { text: 'The camera is disabled, so nothing was sent.' };
      case 'http:429:rate_limited':
        return { text: 'The server is busy with other changes, so nothing was sent. Try again in a moment.', again: true };
      default:
        return { text: 'The server didn’t accept this, so nothing was sent.', again: true };
    }
  })();
  return { kind: OUTCOME_OF[known], code: known, text: `${head} ${text.text}`, again: text.again };
}

/** The line when the client couldn't learn how the apply ended. */
export function unknownLine(code: 'client:unclear' | 'client:plan_gone' | 'client:no_end'): OutcomeLine {
  const why = {
    'client:unclear': 'The server didn’t answer Apply, even when asked again.',
    'client:plan_gone': 'The server no longer has this plan, so it can’t say how it ended.',
    'client:no_end': 'The server hasn’t said how it ended.',
  }[code];
  return { kind: 'not-known', code, text: `${HEAD['not-known']} ${why} Change… reads the camera again.` };
}

// --- Saving applied values as the camera's own ------------------------------------------------------------------

/** The camera's own leaves of a stream with `values` set (a leaf replaced, or added at the end). */
function withLeaves(leaves: readonly ReadSetting[] | undefined, values: readonly Setting[]): ReadSetting[] {
  const out = [...(leaves ?? [])];
  for (const value of values) {
    const at = out.findIndex((leaf) => leaf.key === value.key);
    if (at >= 0) out[at] = { key: value.key, value: value.value };
    else out.push({ key: value.key, value: value.value });
  }
  return out;
}

/**
 * The change that saves a plan's applied values as the camera's own camera video values for `stream`,
 * built from the baseline the person reviewed. The time server is camera-wide, so it is set on both streams (the
 * two must resolve to the same value). It touches exactly those leaves, compared by stream and key, so another
 * change to the camera is no conflict; it is a change of several fields, so a 412 that moved one of them is reviewed,
 * never sent again by itself.
 */
export function ownVideoChange(stream: Profile, settings: readonly Setting[]): Change<Camera> {
  const time = settings.filter((setting) => setting.key === 'time_server');
  const own = settings.filter((setting) => setting.key !== 'time_server');
  const other: Profile = stream === 'main' ? 'sub' : 'main';
  const fields: FieldKey[] = [
    ...settings.map((setting) => leafKey(stream, setting.key)),
    ...time.map((setting) => leafKey(other, setting.key)),
  ];
  return {
    fields,
    // The values hold only for the camera they were verified on: its stream's address and its management address.
    // The engine compares them on every 412 read and every resend, so a moved address is never sent on.
    depends: addressFields(stream),
    apply: (value) => ({
      ...value,
      settings: {
        ...value.settings,
        [stream]: withLeaves(value.settings[stream], [...own, ...time]),
        [other]: time.length ? withLeaves(value.settings[other], time) : value.settings[other],
      },
    }),
  };
}

/** The camera's fields an own-value save on `stream` depends on: that stream's address and the management address. */
export const addressFields = (stream: Profile): FieldKey[] => [`endpoints.${stream}`, 'management'];

/** The settings a plan requested, as the writable leaves `ownVideoChange` takes. */
export function requestedSettings(plan: Item_for_VideoPlan): Setting[] {
  return plan.value.request.settings
    .filter((leaf) => (VIDEO_KEYS as readonly string[]).includes(leaf.key))
    .map((leaf) => ({ key: leaf.key, value: leaf.value }) as Setting);
}
