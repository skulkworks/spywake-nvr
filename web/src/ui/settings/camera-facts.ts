// What Settings says about a camera, as plain functions: its tags in the
// list (the preset it follows, "Own recording", "Own detection"), how it records in words, the line under its name, the
// facts in its page's header and its stream rows. All read the admin mirror's items (the camera, presets, the defaults,
// the camera's analysis overrides) and the camera's health and footage, so nothing here asks the server.
import type { Camera, CameraAnalysis, CameraState, Footage, Health, Mode, Probe, Profile, ReadSetting, StreamHealth, Template } from '../../lib/sw/api';
import type { CatalogCamera } from '../cameras';
import { tileState } from '../tile-state';

/** The recording keys of a stream (the section Recording of a copy), then the retention keys (Retention). */
export const RECORDING_KEYS = ['mode', 'pre_roll_us', 'post_roll_us', 'timed_stills'] as const;
export const RETENTION_KEYS = ['max_age_us', 'max_bytes', 'location_id'] as const;
/** Every policy key: a camera's own values of these are "Own recording". */
export const POLICY_KEYS = [...RECORDING_KEYS, ...RETENTION_KEYS] as const;

type Streams = { readonly main?: readonly ReadSetting[]; readonly sub?: readonly ReadSetting[] };

const has = (settings: Streams | undefined, stream: Profile, key: string) => !!settings?.[stream]?.some((leaf) => leaf.key === key);
const valueOf = (settings: Streams | undefined, stream: Profile, key: string) => settings?.[stream]?.find((leaf) => leaf.key === key)?.value;

/** A tag beside a camera's name in the list. */
type CameraTag = { readonly kind: 'preset' | 'own-recording' | 'own-detection'; readonly text: string };

/**
 * The camera's tags: the preset it follows (by its name; a preset this page doesn't know yet has no tag), "Own
 * recording" when it sets any recording or retention value itself, and "Own detection" when it has any analysis
 * override. Camera video values don't count: they belong to Camera video.
 */
export function cameraTags(camera: Pick<Camera, 'template_id' | 'settings'>, presets: ReadonlyMap<string, Pick<Template, 'name'>>,
  analysis: CameraAnalysis | undefined): CameraTag[] {
  const tags: CameraTag[] = [];
  const preset = camera.template_id ? presets.get(camera.template_id) : undefined;
  if (preset) tags.push({ kind: 'preset', text: preset.name });
  if (POLICY_KEYS.some((key) => has(camera.settings, 'main', key) || has(camera.settings, 'sub', key))) {
    tags.push({ kind: 'own-recording', text: 'Own recording' });
  }
  if (analysis && Object.keys(analysis).length > 0) tags.push({ kind: 'own-detection', text: 'Own detection' });
  return tags;
}

/** Where a value comes from: the camera itself, its preset, or the defaults. */
export type Source = { readonly kind: 'own' } | { readonly kind: 'preset'; readonly id: string } | { readonly kind: 'default' };

/**
 * A stream's value of a policy key as the server resolves it (the camera's own, else its preset's, else the
 * defaults'), and where it came from. Undefined when none of them has it (the defaults always do on a real server).
 */
export function effectiveValue(stream: Profile, key: string, camera: Pick<Camera, 'template_id' | 'settings'>,
  preset: Pick<Template, 'settings'> | undefined, defaults: Streams | undefined): { readonly value: unknown; readonly source: Source } | undefined {
  if (has(camera.settings, stream, key)) return { value: valueOf(camera.settings, stream, key), source: { kind: 'own' } };
  if (preset && camera.template_id && has(preset.settings, stream, key)) {
    return { value: valueOf(preset.settings, stream, key), source: { kind: 'preset', id: camera.template_id } };
  }
  if (has(defaults, stream, key)) return { value: valueOf(defaults, stream, key), source: { kind: 'default' } };
  return undefined;
}

export type RecordChoice = { readonly id: string; readonly label: string; readonly main: Mode; readonly sub: Mode; readonly common: boolean };

/** The Record pop-up's choices, all nine combinations: the five people use, then (after a separator) the other four. */
export const RECORD_CHOICES: readonly RecordChoice[] = [
  { id: 'both', label: 'Main and sub all the time', main: 'continuous', sub: 'continuous', common: true },
  { id: 'sub-main-events', label: 'Sub all the time, main around events', main: 'incidents', sub: 'continuous', common: true },
  { id: 'both-events', label: 'Both around events', main: 'incidents', sub: 'incidents', common: true },
  { id: 'sub-only', label: 'Sub all the time, no main', main: 'off', sub: 'continuous', common: true },
  { id: 'off', label: 'Don’t record: live only', main: 'off', sub: 'off', common: true },
  { id: 'main-sub-events', label: 'Main all the time, sub around events', main: 'continuous', sub: 'incidents', common: false },
  { id: 'main-only', label: 'Main all the time, no sub', main: 'continuous', sub: 'off', common: false },
  { id: 'main-events', label: 'Main around events, no sub', main: 'incidents', sub: 'off', common: false },
  { id: 'sub-events', label: 'Sub around events, no main', main: 'off', sub: 'incidents', common: false },
];

/** The choice for two modes; undefined only for a value no server writes. */
export function recordChoice(main: unknown, sub: unknown): RecordChoice | undefined {
  return RECORD_CHOICES.find((choice) => choice.main === main && choice.sub === sub);
}

/** How a camera records, in the Record pop-up's words, from its effective modes. Null when they aren't known yet. */
export function howItRecords(camera: Pick<Camera, 'template_id' | 'settings'>, preset: Pick<Template, 'settings'> | undefined,
  defaults: Streams | undefined): string | null {
  return recordChoice(effectiveValue('main', 'mode', camera, preset, defaults)?.value, effectiveValue('sub', 'mode', camera, preset, defaults)?.value)?.label ?? null;
}

/** Whether either stream is recording now, from the camera's footage entry (capability footage.mirror); null without one. */
export function recordingNow(footage: Footage | undefined | null): boolean | null {
  if (footage === null) return null;
  return !!(footage?.main?.recording_since_us != null || footage?.sub?.recording_since_us != null);
}

/**
 * The parts of the line under a camera's name in the list after its state in words: "recording" or "not
 * recording" while it is meant to record, then how it records. A Disabled camera says what that means instead.
 */
export function listLineParts(state: CameraState, recording: boolean | null, record: string | null): string[] {
  if (state === 'disabled') return ['Not recording or detecting. Its past events stay in Events.'];
  const parts: string[] = [];
  const meantTo = record !== null && record !== 'Don’t record: live only';
  if (recording !== null && (meantTo || recording)) parts.push(recording ? 'recording' : 'not recording');
  if (record) parts.push(record);
  return parts;
}

/**
 * A problem with the camera's picture, for its own line under the name: what its tile would say under its name
 * ("No picture since 09:31 · tried again 2 min ago" and the like), or null while it's live, connecting at first, or off.
 */
export function problemLine(state: CameraState, health: Health | undefined, now: number, timeZone: string): string | null {
  if (state === 'disabled' || !health) return null;
  const tile = tileState({ health, now, timeZone });
  if (tile.tone === 'live' || tile.tone === 'off' || !tile.detail) return null;
  return `${tile.detail}${tile.more ?? ''}`;
}

/** "H.265" for hevc, "H.264" for avc; another codec by its own name. */
export function codecName(codec: string | null | undefined): string | null {
  if (!codec) return null;
  if (codec === 'hevc') return 'H.265';
  if (codec === 'avc') return 'H.264';
  return codec.toUpperCase();
}

const size = (probe: Probe) => (probe.width && probe.height ? `${probe.width}×${probe.height}` : null);
const fps = (probe: Probe) => (probe.fps ? `${Math.round(probe.fps * 10) / 10} fps` : null);

/**
 * "every 4 s", "every 0.5 s" below two seconds, or "every 40 ms" below a tenth of a second (an all-intra stream):
 * how often a key picture comes, from the stream's median. Never "every 0 s".
 */
export function keyEveryText(us: number): string {
  if (us < 100_000) return `every ${Math.max(1, Math.round(us / 1_000))} ms`;
  const seconds = us / 1_000_000;
  return seconds < 1.95 ? `every ${Math.round(seconds * 10) / 10} s` : `every ${Math.round(seconds)} s`;
}

/** "Mbit/s" with one decimal, "kbit/s" below 1 Mbit/s. */
export function bitrateText(bps: number): string {
  if (bps >= 1_000_000) return `${(Math.round(bps / 100_000) / 10).toLocaleString('en-GB')} Mbit/s`;
  return `${Math.max(1, Math.round(bps / 1000))} kbit/s`;
}

/**
 * The facts in the camera page's header: "H.265 3840×2160 at 20 fps, sub 1280×720" from what health measures in
 * each stream. Null before anything is measured.
 */
export function headerFacts(health: Health | undefined): string | null {
  const main = health?.streams.main.probe;
  const sub = health?.streams.sub.probe;
  const parts: string[] = [];
  if (main) {
    const words = [codecName(main.codec), size(main)].filter(Boolean).join(' ');
    const rate = fps(main);
    if (words) parts.push(rate ? `${words} at ${rate}` : words);
  }
  if (sub && size(sub)) parts.push(`sub ${size(sub)}`);
  return parts.length ? parts.join(', ') : null;
}

const STREAM_STATES: Readonly<Record<StreamHealth['state'], string>> = {
  live: 'Live',
  connecting: 'Connecting',
  stalled: 'Stalled',
  refused: 'Refused',
  auth_failed: 'The camera refused the login',
  unsupported: 'Unsupported video',
  offline: 'Offline',
  disabled: 'Off',
};

/** A stream row's line in the Connection group: its state, then what health measures in it. */
export function streamLine(stream: StreamHealth | undefined): string {
  if (!stream) return 'No state yet';
  const parts = [STREAM_STATES[stream.state] ?? stream.state];
  if (stream.state === 'live' || stream.state === 'stalled') {
    const probe = stream.probe;
    const codec = codecName(probe.codec);
    if (codec) parts.push(codec);
    const pixels = size(probe);
    if (pixels) parts.push(pixels);
    const rate = fps(probe);
    if (rate) parts.push(rate);
    if (probe.bitrate_bps) parts.push(bitrateText(probe.bitrate_bps));
    if (probe.median_key_interval_us) parts.push(`a key picture ${keyEveryText(probe.median_key_interval_us)}`);
  }
  return parts.join(' · ');
}

/** The camera's state in words for its page's header, before the link to the list. */
export const STATE_SENTENCE: Readonly<Record<CameraState, { readonly name: string; readonly text: string }>> = {
  active: { name: 'Active.', text: 'Shown in the grid. Records, detects events and notifies.' },
  hidden: { name: 'Hidden.', text: 'Not shown in the grid on any device. Still records, detects events and notifies.' },
  disabled: { name: 'Disabled.', text: 'Not recording or detecting. Its past events stay in Events.' },
};

/** A count of cameras in words for the list's description: "No cameras", "One camera", "Ten cameras", "12 cameras". */
export function camerasCount(count: number): string {
  const words = ['No cameras', 'One camera', 'Two cameras', 'Three cameras', 'Four cameras', 'Five cameras', 'Six cameras',
    'Seven cameras', 'Eight cameras', 'Nine cameras', 'Ten cameras'];
  return words[count] ?? `${count.toLocaleString('en-GB')} cameras`;
}

const HTTP_SCHEMES = new Set(['http:', 'https:']);
const STREAM_SCHEMES = new Set(['rtsp:', 'rtsps:', 'http:', 'https:']);

function parseAddress(raw: string | null | undefined): URL | null {
  const text = raw?.trim();
  // An explicit host after `://`: the URL parser would otherwise read `https:///onvif` or `https:onvif` as the host
  // `onvif`.
  if (!text || !/^[a-z][a-z0-9+.-]*:\/\/[^/]/i.test(text)) return null;
  try {
    return new URL(text);
  } catch {
    return null;
  }
}

function originUrl(protocol: string, hostname: string, port: string): string | null {
  if (!HTTP_SCHEMES.has(protocol) || !hostname) return null;
  const host = hostname.includes(':') && !hostname.startsWith('[') ? `[${hostname}]` : hostname;
  try {
    const built = new URL(`${protocol}//${host}${port ? `:${port}` : ''}/`);
    if (!HTTP_SCHEMES.has(built.protocol) || !built.hostname || built.username || built.password || built.pathname !== '/' || built.search || built.hash) {
      return null;
    }
    return built.href;
  } catch {
    return null;
  }
}

/**
 * The address of a camera's own web interface: its management address (scheme, host and port only, never user
 * info, path or query), else its main or sub stream's host as `http://<host>/` without the RTSP port. Only `http` and
 * `https`; IPv6 hosts in brackets; null when nothing valid is set.
 */
export function cameraWebPage(
  camera: Pick<Camera, 'management' | 'endpoints'> | null | undefined,
): string | null {
  if (!camera) return null;
  const management = camera.management?.url?.trim();
  if (management) {
    const parsed = parseAddress(management);
    return parsed && HTTP_SCHEMES.has(parsed.protocol) ? originUrl(parsed.protocol, parsed.hostname, parsed.port) : null;
  }
  for (const endpoint of [camera.endpoints?.main, camera.endpoints?.sub]) {
    const parsed = parseAddress(endpoint);
    if (!parsed || !STREAM_SCHEMES.has(parsed.protocol)) continue;
    const address = originUrl('http:', parsed.hostname, '');
    if (address) return address;
  }
  return null;
}

/** The cameras directly before and after the current camera in the list's order. */
type CameraNeighbours = {
  readonly prev: Pick<CatalogCamera, 'id' | 'name'>;
  readonly next: Pick<CatalogCamera, 'id' | 'name'>;
};

/**
 * The previous and next cameras around `cameraId` in the list's order, wrapping at both ends.
 * Null when there are fewer than two cameras or `cameraId` isn't in the list.
 */
export function cameraNeighbours(
  cameras: readonly Pick<CatalogCamera, 'id' | 'name'>[],
  cameraId: string,
): CameraNeighbours | null {
  if (cameras.length < 2) return null;
  const at = cameras.findIndex((camera) => camera.id === cameraId);
  if (at < 0) return null;
  return {
    prev: cameras[(at - 1 + cameras.length) % cameras.length],
    next: cameras[(at + 1) % cameras.length],
  };
}
