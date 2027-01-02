// The camera page's writes, as plain functions over the save engine: the camera's
// replace adapter (a PUT carries its whole writable value, from the authoritative item), Rename, the Connection form's
// fields, and the login it uses. A login's password lives only in the sheet that takes it: it is never part of a
// draft, a comparison or a line, and left empty it is left out of the PUT, so the server keeps the saved one.
import type { Camera, CameraEventsMode, SoundMode, SpeakerMode, Credential, Item_for_Camera, Item_for_Credential, PutCamera, PutCredential } from '../../lib/sw/api';
import type { Precondition, Result } from '../../lib/sw/control';
import type { Change, Item, ReplaceAdapter } from './engine';
import { pathField, settingsFields } from './fields';

/** What the camera page's writes need from the API client. */
export type CameraClient = {
  camera(id: string, signal?: AbortSignal): Promise<Result<Item_for_Camera>>;
  putCamera(id: string, body: PutCamera, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Camera>>;
  credential(id: string, signal?: AbortSignal): Promise<Result<Item_for_Credential>>;
  putCredential(id: string, body: PutCredential, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Credential>>;
};

/**
 * The PUT for a camera's whole writable value as read: its name, state, addresses, management, login, preset and
 * own settings. `state` is sent and `enabled` is not, so the write never moves the camera between Active and Hidden.
 * Its sound and its speaker go along where the item says them, so nothing else that is saved changes them: left out, the server keeps them.
 */
export function cameraPut(camera: Camera): PutCamera {
  return {
    name: camera.name,
    state: camera.state ?? (camera.enabled ? 'active' : 'disabled'),
    ...(camera.camera_events != null ? { camera_events: camera.camera_events } : {}),
    ...(camera.sound === 'off' || camera.sound === 'live' || camera.sound === 'recorded' ? { sound: camera.sound } : {}),
    ...(camera.speaker === 'off' || camera.speaker === 'on' ? { speaker: camera.speaker } : {}),
    endpoints: { main: camera.endpoints.main ?? null, sub: camera.endpoints.sub ?? null },
    management: camera.management ? { url: camera.management.url, driver: camera.management.driver } : null,
    credential_id: camera.credential_id ?? null,
    template_id: camera.template_id ?? null,
    settings: camera.settings as PutCamera['settings'],
  };
}

const itemOf = <T>(result: Result<{ readonly version: number; readonly value: T }>): Result<Item<T>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

/** The camera item is shared by Recording, Camera video, and the camera's forms. */
export function cameraTarget(id: string, name?: string) {
  const href = `/settings/cameras/${id}`;
  return { key: `camera/${id}`, href, pages: ['/settings/cameras', href, href + '/streams', href + '/detection'], setting: 'Camera settings', name };
}

/** The replace adapter for one camera (4.6 Replace): the mirror's item when it has one, a GET otherwise. */
export function cameraAdapter(client: CameraClient, id: string, mirrored: () => Item<Camera> | null): ReplaceAdapter<Camera> {
  return {
    target: cameraTarget(id, mirrored()?.value.name),
    read: async (signal) => itemOf(await client.camera(id, signal)),
    write: async (value, version, signal) => itemOf(await client.putCamera(id, cameraPut(value), { match: `"${version}"` }, signal)),
    fields: settingsFields as (value: Camera, key: string) => unknown,
    mirrored,
  };
}

/** Rename: the name alone, compared exactly, so a change elsewhere to anything else is no conflict. */
export function renameChange<T extends { name: string } = Camera>(name: string): Change<T> {
  return { fields: ['name'], apply: (value) => ({ ...value, name }) };
}

/** Camera's own events mode alone (`incidents.camera_events`), compared exactly. */
export function cameraEventsChange(mode: CameraEventsMode): Change<Camera> {
  return { fields: ['camera_events'], apply: (value) => ({ ...value, camera_events: mode }) };
}

/** The camera's sound alone. */
export function soundChange(mode: SoundMode): Change<Camera> {
  return { fields: ['sound'], apply: (value) => ({ ...value, sound: mode }) };
}

/** Whether its speaker may be talked through, alone. */
export function speakerChange(mode: SpeakerMode): Change<Camera> {
  return { fields: ['speaker'], apply: (value) => ({ ...value, speaker: mode }) };
}

/** The Connection form's fields: each stream's address, the management address and type, the login. */
export const CONNECTION_FIELDS = ['endpoints.main', 'endpoints.sub', 'management', 'credential_id'] as const;

/** Sets one of the form's fields on a camera value (the `FormDraft` setter). */
export function setConnectionField(value: Camera, key: string, field: unknown): Camera {
  switch (key) {
    case 'endpoints.main':
      return { ...value, endpoints: { ...value.endpoints, main: (field as string | null) ?? null } };
    case 'endpoints.sub':
      return { ...value, endpoints: { ...value.endpoints, sub: (field as string | null) ?? null } };
    case 'management':
      return { ...value, management: (field as Camera['management']) ?? null };
    case 'credential_id':
      return { ...value, credential_id: (field as string | null) ?? null };
    default:
      return value;
  }
}

/** A field of the form, for comparisons and the review (an address left empty is no address). */
export function connectionField(value: Camera, key: string): unknown {
  const field = pathField(value, key);
  return field === undefined || field === '' ? null : field;
}

/** An address as typed: trimmed, and empty is none. */
export const typedAddress = (text: string): string | null => (text.trim() === '' ? null : text.trim());

/** The management the form sends: none without a type or an address. */
export function typedManagement(driver: string, url: string): Camera['management'] {
  const address = url.trim();
  return driver && address ? { driver, url: address } : null;
}

/** A login as the Connection form writes it: its name and user name, and a typed password while a write is out. */
export type Login = Credential & { readonly password?: string };

/** The login without its password: as the server shows it, and all an outcome or the writer's history keeps. */
function hidePassword(value: Login): Login {
  if (!('password' in value)) return value;
  const { password: _password, ...shown } = value;
  return shown;
}

/**
 * The replace adapter for one login (`/credentials/{id}`). The password is a write-only field (`secrets`): sent only
 * when typed, never read back, and hidden from outcomes and the history (`hide`).
 */
export function credentialAdapter(client: CameraClient, id: string, mirrored: () => Item<Login> | null): ReplaceAdapter<Login> {
  return {
    target: { key: `credential/${id}`, href: '/settings/cameras', pages: [], setting: 'Camera login', name: mirrored()?.value.name },
    read: async (signal) => itemOf(await client.credential(id, signal)),
    write: async (value, version, signal) => itemOf(await client.putCredential(id, credentialPut(value, value.password ?? ''), { match: `"${version}"` }, signal)),
    fields: (value, key) => pathField(value, key),
    mirrored,
    secrets: ['password'],
    hide: (value) => hidePassword(value),
  };
}

/**
 * A login's PUT: its name and user name, and the password only when one was typed. Left empty (or only spaces), the
 * password is left out and the server keeps the saved one.
 */
export function credentialPut(value: Credential, password: string): PutCredential {
  const body: PutCredential = { name: value.name, username: value.username };
  if (password !== '') body.password = password;
  return body;
}

/**
 * The change to a saved login from the Connection form: its user name, and a typed password, which replaces the
 * write-only value (`replaces`). Either way it is a form's save (`review`): after a 412 it is reviewed, never sent again
 * by itself, even when only the password moved elsewhere, which no public field shows.
 */
export function loginChange(username: string, password: string): Change<Login> {
  return password !== ''
    ? { fields: ['username', 'password'], replaces: ['password'], review: true, apply: (value) => ({ ...value, username, password }) }
    : { fields: ['username'], review: true, apply: (value) => ({ ...hidePassword(value), username }) };
}
