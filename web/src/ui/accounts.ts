// People, their devices and integration keys as the mirror holds them (api.md "Mirror and event stream": the `user`,
// `device` and `key` kinds). An admin's mirror carries every one; a viewer's carries only their own devices. Plain
// projections of the mirror's state, like `cameras.ts`, published by the session (`SessionStore.people`).
import type { PrincipalToken, User } from '../lib/sw/api';
import { resources, type MirrorState } from '../lib/sw/mirror';

/** One mirrored item: its ID, its version (an `If-Match`) and its value. */
export type Held<T> = { readonly id: string; readonly version: number; readonly value: T };

export type People = {
  /** Every person, by ID (admins only). */
  readonly users: ReadonlyMap<string, Held<User>>;
  /** Signed-in devices, by ID: every one for an admin, a viewer's own otherwise. */
  readonly devices: ReadonlyMap<string, Held<PrincipalToken>>;
  /** Integration keys, by ID (admins only). */
  readonly keys: ReadonlyMap<string, Held<PrincipalToken>>;
};

export function peopleFrom(state: MirrorState): People {
  return {
    users: new Map(resources(state, 'user').map(({ id, version, resource }) => [id, { id, version, value: resource.data }])),
    devices: new Map(resources(state, 'device').map(({ id, version, resource }) => [id, { id, version, value: resource.data }])),
    keys: new Map(resources(state, 'key').map(({ id, version, resource }) => [id, { id, version, value: resource.data }])),
  };
}
