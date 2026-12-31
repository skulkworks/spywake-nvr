// How the save engine names fields when it compares two values after a 412: recording
// leaves by stream and key, grants by camera ID, anything else by its path. Sections pass these as their `Fields`.
import type { Fields } from './engine';

type Leaf = { readonly key: string; readonly value: unknown };
type Streams = { readonly main?: readonly Leaf[]; readonly sub?: readonly Leaf[] };
type Grant = { readonly camera_id: string };

/** `settings.main.max_age_us`: a recording leaf, by stream and key. */
export const leafKey = (stream: 'main' | 'sub', key: string) => `settings.${stream}.${key}`;
/** `grants.<camera ID>`: one camera's grant. */
export const grantKey = (cameraId: string) => `grants.${cameraId}`;

/** A field by its dotted path through objects (`name`, `management.url`). */
export function pathField(value: unknown, key: string): unknown {
  let at: unknown = value;
  for (const part of key.split('.')) {
    if (typeof at !== 'object' || at === null) return undefined;
    at = (at as Record<string, unknown>)[part];
  }
  return at;
}

/**
 * Fields of a value with recording leaves (`settings.{main,sub}` lists of `{key, value}`) and grants (`grants`, a list
 * of `{camera_id, …}`): a leaf is compared by stream and key, so another leaf changing is not a conflict; a grant by
 * camera ID, so another camera's grant changing is not one either. Anything else by its path.
 */
export const settingsFields: Fields<unknown> = (value, key) => {
  const leaf = /^settings\.(main|sub)\.(.+)$/.exec(key);
  if (leaf) {
    const streams = pathField(value, 'settings') as Streams | undefined;
    return streams?.[leaf[1] as 'main' | 'sub']?.find((item) => item.key === leaf[2])?.value;
  }
  const grant = /^grants\.(.+)$/.exec(key);
  if (grant) {
    const grants = pathField(value, 'grants') as readonly Grant[] | undefined;
    return grants?.find((item) => item.camera_id === grant[1]);
  }
  return pathField(value, key);
};
