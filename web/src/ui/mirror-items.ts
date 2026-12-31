// The mirror's items as the pages read and writes them: each with its version, for the next `If-Match`.
import type { KnownResource, MirrorState } from '../lib/sw/mirror';
import type { Item } from './settings/engine';

type Value<K extends string> = KnownResource<K>['data'];

/** The item of `kind` with `id`, or the only one of a kind that has one (`defaults`, `analysis`); null when the mirror doesn't have it (yet). */
export function itemIn<K extends string>(state: MirrorState | null, kind: K, id?: string): Item<Value<K>> | null {
  const entries = state?.kinds.get(kind);
  const entry = id === undefined ? entries?.values().next().value : entries?.get(id);
  return entry ? { version: entry.version, value: (entry.resource as KnownResource<K>).data as Value<K> } : null;
}

/** Every item of `kind`, by ID. */
export function itemsIn<K extends string>(state: MirrorState | null, kind: K): Map<string, Item<Value<K>>> {
  return new Map([...(state?.kinds.get(kind) ?? [])].map(([id, entry]) => [id, { version: entry.version, value: (entry.resource as KnownResource<K>).data as Value<K> }]));
}
