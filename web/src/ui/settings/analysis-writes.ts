// The shared analysis write adapter: the installation's analysis
// settings (`/analysis`) and a camera's own analysis values (`/cameras/{id}/analysis`, sparse over the defaults), each
// written whole from the authoritative item through `ItemWriter`. The Detection page and a camera's Events group use
// it, and so does the Storage page's Keep stills up to (`stillsSpaceChange`).
//
// - **The opt-ins.** A server with `analysis.preview` writes the stills fields (the cadence `preview_every_us` and the
//   space `preview_max_bytes`) only for a PUT that asks with `?fields=preview`, and one with `analysis.record_classes`
//   writes `record_classes` (what starts a recording) only for a PUT that asks with `?fields=record_classes`. Every PUT
//   here asks for each the server has, and then carries what the authoritative item holds, so a write about one field
//   never changes them by accident. Without a capability the body leaves its fields out (the server would ignore them
//   anyway).
// - **Never `models`.** The installed packages are read-only, and a PUT that carries them is refused.
// - **Field names.** `/analysis` fields are named by path (`defaults.schedule`, `detector.model`, `preview_max_bytes`),
//   so two pages changing different fields of it never conflict: the engine sends the second write again on the item
//   the first one made. A camera's fields are its override keys.
// - **Sources.** A camera's rows say where each value comes from; the effective view gives it per key, with the versions
//   of the two items it was resolved from. `resolveEffective` resolves it from the two items as the server does
//   (`sw-control`'s effective analysis: a key the camera's overrides hold is the camera's, any other the server's), so
//   the rows follow the mirror at once and show this page's writes while they are out.
import type {
  AnalysisSettings, CameraAnalysis, CameraAnalysisValues, EffectiveAnalysis, Item_for_AnalysisSettings, Item_for_CameraAnalysis,
  PutAnalysisSettings, PutCameraAnalysis,
} from '../../lib/sw/api';
import { versionTag, type AnalysisField, type Result } from '../../lib/sw/control';
import { sameValue, type Change, type Item, type ReplaceAdapter } from './engine';
import { pathField } from './fields';

/** What the adapter needs from the API client (`Control`). */
export type AnalysisClient = {
  analysis(signal?: AbortSignal): Promise<Result<Item_for_AnalysisSettings>>;
  putAnalysis(body: PutAnalysisSettings, match: string, fields: readonly AnalysisField[], signal?: AbortSignal): Promise<Result<Item_for_AnalysisSettings>>;
  cameraAnalysis(id: string, signal?: AbortSignal): Promise<Result<Item_for_CameraAnalysis>>;
  putCameraAnalysis(id: string, body: PutCameraAnalysis, match: string, fields: readonly AnalysisField[], signal?: AbortSignal): Promise<Result<Item_for_CameraAnalysis>>;
};

/** The fields the server writes only when a PUT asks (`?fields=`): a camera's, which the installation's settings have too. */
const OPT_INS: readonly AnalysisField[] = ['preview', 'record_classes'];

/** The stills cadence's key, in the defaults and a camera's overrides (capability analysis.preview). */
export const EVERY = 'preview_every_us';
/** The stills space's key, in the installation's analysis settings (capability analysis.preview). */
export const CAP = 'preview_max_bytes';
/** The full-size timed stills space cap's key, in the installation's analysis settings (capability stills.timed). */
export const TIMED_CAP = 'timed_stills_max_bytes';
/** What starts a recording's key, in the defaults and a camera's overrides (capability analysis.record_classes). */
export const RECORD = 'record_classes';

/** The camera analysis keys, in the order rows show them. */
const ANALYSIS_KEYS = [
  'enabled', 'schedule', 'preview', EVERY, RECORD, 'motion_records', 'motion_notifies', 'source', 'display_aspect', 'mask_overlays',
  'overlay_view', 'duplicate_iou', 'duplicate_contained', 'min_confidence', 'strong_confidence', 'detail_tiles', 'detected_by',
] as const satisfies readonly (keyof CameraAnalysisValues)[];
export type AnalysisKey = typeof ANALYSIS_KEYS[number];

const itemOf = <T>(result: Result<{ readonly version: number; readonly value: T }>): Result<Item<T>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

/**
 * The PUT for the installation's analysis settings as read: every member the item has (a member or a default this
 * version of the app doesn't know included, so an older client keeps what it doesn't know), with the
 * defaults' `record_classes` null when the item has none. The full-size stills' space only on a server that keeps them
 * (`timedStills`). Never the installed models.
 */
export function analysisPut(value: AnalysisSettings, timedStills: boolean): PutAnalysisSettings {
  const { models: _models, [TIMED_CAP]: timedCap, ...rest } = value;
  return {
    ...rest, detector: { ...value.detector }, defaults: { ...value.defaults, [RECORD]: value.defaults[RECORD] ?? null },
    ...(timedStills && timedCap !== undefined ? { [TIMED_CAP]: timedCap } : {}),
  };
}

/**
 * The replace adapter for `/analysis` (4.6 Replace). `timedStills` says whether the server keeps
 * full-size stills now. `mirrored` is the mirror's item (kind `analysis`), which a 412 uses when it is newer than what
 * was sent.
 */
export function analysisAdapter(client: AnalysisClient, mirrored: () => Item<AnalysisSettings> | null,
  timedStills: () => boolean): ReplaceAdapter<AnalysisSettings> {
  return {
    target: { key: 'analysis', href: '/settings/detection', pages: ['/settings/detection', '/settings/detection/advanced', '/settings/storage'], setting: 'Detection settings' },
    read: async (signal) => itemOf(await client.analysis(signal)),
    write: async (value, version, signal) => {
      const timed = timedStills();
      const fields: AnalysisField[] = [...OPT_INS, ...(timed ? ['timed_stills' as const] : []), ...(value.search ? ['search' as const] : [])];
      return itemOf(await client.putAnalysis(analysisPut(value, timed), versionTag(version), fields, signal));
    },
    fields: (value, key) => pathField(value, key),
    mirrored,
  };
}

/**
 * The replace adapter for one camera's own analysis values. `deps` names the versions of the two items a row's value
 * is resolved from (`analysis` and `camera_analysis`), as the effective view gives them.
 */
export function cameraAnalysisAdapter(client: AnalysisClient, cameraId: string, mirrored: () => Item<CameraAnalysis> | null,
  deps?: () => Readonly<Record<string, number>>, name?: string): ReplaceAdapter<CameraAnalysis> {
  return {
    target: { key: `camera-analysis/${cameraId}`, href: `/settings/cameras/${cameraId}`, pages: [`/settings/cameras/${cameraId}`, `/settings/cameras/${cameraId}/detection`], setting: 'Detection settings', name },
    read: async (signal) => itemOf(await client.cameraAnalysis(cameraId, signal)),
    write: async (value, version, signal) => itemOf(await client.putCameraAnalysis(cameraId, { ...value }, versionTag(version), OPT_INS, signal)),
    fields: (value, key) => value[key],
    mirrored,
    ...(deps ? { deps } : {}),
  };
}

// --- Changes ----------------------------------------------------------------------------------------------------

type Patch = Partial<Record<AnalysisKey, unknown>>;

/**
 * Sets default camera values (the Detection page's rows): each key is the field `defaults.<key>`. `depends`: the row's
 * other keys, which the change assumes as they were shown (the Starts a recording row's).
 */
export function defaultsChange(patch: Patch, depends: readonly string[] = []): Change<AnalysisSettings> {
  const keys = Object.keys(patch);
  return {
    fields: keys.map((key) => `defaults.${key}`),
    ...(depends.length ? { depends: depends.map((key) => `defaults.${key}`) } : {}),
    apply: (value) => ({ ...value, defaults: { ...value.defaults, ...patch } as CameraAnalysisValues }),
  };
}

/** Sets the detector's model (`name@version`), after the person confirmed it. */
export function modelChange(model: string): Change<AnalysisSettings> {
  return { fields: ['detector.model'], apply: (value) => ({ ...value, detector: { ...value.detector, model } }) };
}

/** Sets where the detector runs. */
export function computeChange(compute: AnalysisSettings['detector']['compute']): Change<AnalysisSettings> {
  return { fields: ['detector.compute'], apply: (value) => ({ ...value, detector: { ...value.detector, compute } }) };
}

/** Switches search in words on or off (`search`, which a server from before it doesn't have). */
export function searchChange(enabled: boolean): Change<AnalysisSettings> {
  return { fields: ['search.enabled'], apply: (value) => ({ ...value, search: { ...value.search, enabled } }) };
}

/** Sets how much space stills may use (the Storage page's Keep stills up to; needs `analysis.preview`). */
export function stillsSpaceChange(bytes: number): Change<AnalysisSettings> {
  return { fields: [CAP], apply: (value) => ({ ...value, [CAP]: bytes }) };
}

/** Sets how much space full-size timed stills may use (needs `stills.timed`). */
export function timedStillsSpaceChange(bytes: number): Change<AnalysisSettings> {
  return { fields: [TIMED_CAP], apply: (value) => ({ ...value, [TIMED_CAP]: bytes }) };
}

/** Gives a camera its own values: each key becomes one of its overrides. `depends` as for [`defaultsChange`]. */
export function ownChange(patch: Patch, depends: readonly string[] = []): Change<CameraAnalysis> {
  return { fields: Object.keys(patch), ...(depends.length ? { depends } : {}), apply: (value) => ({ ...value, ...patch }) };
}

/** Use default: the camera's own values for `keys` are removed, so it follows the defaults for them again. */
export function useDefaultChange(keys: readonly string[]): Change<CameraAnalysis> {
  return {
    fields: [...keys],
    apply: (value) => Object.fromEntries(Object.entries(value).filter(([key]) => !keys.includes(key))),
  };
}

/**
 * What a camera's row shows for `keys`: its own values where it holds them, the defaults' otherwise. An edit records
 * them when it starts and they are read again before it is sent, so an inherited value moved meanwhile is a conflict,
 * never a silent save.
 */
export function rowFigures(defaults: Readonly<Record<string, unknown>>, own: CameraAnalysis, keys: readonly string[]): Record<string, unknown> {
  const values: Record<string, unknown> = { ...defaults, ...own };
  return Object.fromEntries(keys.map((key) => [key, values[key]]));
}

/** The defaults a camera's own values give way to: the defaults' value for each key it holds, both stills keys for either. */
export function adoptedDefaults(own: CameraAnalysis, defaults: Readonly<Record<string, unknown>>): Record<string, unknown> {
  const keys = new Set(Object.keys(own));
  if (keys.has('preview') || keys.has(EVERY)) keys.add('preview').add(EVERY);
  return Object.fromEntries([...keys].map((key) => [key, defaults[key]]));
}

/**
 * Use Defaults on the Detection page: every own value the camera holds as the person saw them goes, those this
 * version of the app doesn't know included (the sheet names them). A reviewed change:
 * a value set elsewhere meanwhile is reviewed, never removed unseen. The defaults it adopts are read again
 * before it is sent (`readAdopted`).
 */
export function useDefaultsChange(seen: CameraAnalysis): Change<CameraAnalysis> {
  return { ...useDefaultChange(Object.keys(seen)), review: true };
}

/** What `readAdopted` found: the same defaults as shown, or moved ones; either with what was read and its version. */
type Adopted =
  | { readonly kind: 'same' | 'moved'; readonly defaults: CameraAnalysisValues; readonly version: number }
  | { readonly kind: 'failed' };

/**
 * The defaults a reset adopts, read from the server on every confirmation whatever the mirror's version,
 * and compared for the keys `own` gives way on with what the person was shown. The version is the read's,
 * never the mirror's. The window between this read and the camera's PUT is a request on the server's own machine.
 */
export async function readAdopted(client: Pick<AnalysisClient, 'analysis'>, own: CameraAnalysis, shown: Readonly<Record<string, unknown>>,
  signal?: AbortSignal): Promise<Adopted> {
  const read = await client.analysis(signal);
  if (!read.ok) return { kind: 'failed' };
  const defaults = read.value.value.defaults;
  const same = sameValue(adoptedDefaults(own, shown), adoptedDefaults(own, defaults));
  return { kind: same ? 'same' : 'moved', defaults, version: read.value.version };
}

// --- Effective values -------------------------------------------------------------------------------------------

/**
 * A camera's effective analysis from the two items, as the server resolves it: the defaults, with each key the camera
 * holds in its place (source `camera`), every other key `server`. Versions are the items'.
 */
export function resolveEffective(cameraId: string, analysis: Item<AnalysisSettings>, own: Item<CameraAnalysis>): EffectiveAnalysis {
  const values = { ...analysis.value.defaults } as Record<string, unknown>;
  const sources: Record<string, string> = {};
  for (const key of Object.keys(values)) sources[key] = 'server';
  for (const [key, value] of Object.entries(own.value)) {
    if (!(key in values) && !ANALYSIS_KEYS.includes(key as AnalysisKey)) continue;
    values[key] = value;
    sources[key] = 'camera';
  }
  return {
    camera_id: cameraId,
    values: values as CameraAnalysisValues,
    sources,
    analysis_version: analysis.version,
    camera_analysis_version: own.version,
  };
}
