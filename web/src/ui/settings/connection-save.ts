// The Connection form's Save as one function over
// the save engine, so its two requests are tested with fakes and held answers. The login comes first (a new one
// created, a saved one changed), then the camera, pointed at it. The whole save belongs to the sheet's scope: the
// sign-in and the camera page that opened the sheet. If that scope ends between the two requests, the second is not
// sent; every request carries the scope's abort signal through the engine.
import type { Camera, Credential } from '../../lib/sw/api';
import { CONNECTION_FIELDS, connectionField, credentialAdapter, credentialPut, loginChange, type CameraClient, type Login } from './camera-writes';
import { create, ItemWriter, sameValue, type EngineContext, type FormDraft, type Item, type Outcome } from './engine';

/** What Save does with the login. */
export type LoginPlan =
  /** None, or a saved login left as it was. */
  | { readonly kind: 'keep' }
  /**
   * A saved login changed: `seen` is the login as the sheet showed it, taken when it was shown or chosen (its version
   * and public fields); its user name and, when typed, a new password.
   */
  | { readonly kind: 'edit'; readonly id: string; readonly seen: Item<Credential>; readonly username: string; readonly password: string }
  /** A new login, created under `id`: one ID for the whole attempt, so a Save again after no answer never makes two. */
  | { readonly kind: 'new'; readonly id: string; readonly name: string; readonly username: string; readonly password: string };

type ConnectionResult =
  /** Saved: the camera itself (the server connects to it again), or only its login. */
  | { readonly kind: 'saved'; readonly camera: boolean }
  /**
   * The saved login changed elsewhere since the sheet showed it (its version moved, whether or not a public field did),
   * or the save of it went to review: nothing of this Save was sent. `current` is the login now, public fields only.
   */
  | { readonly kind: 'login-review'; readonly current: Item<Credential> }
  /** The saved login is gone. */
  | { readonly kind: 'login-gone' }
  /** The login wasn't saved: the engine's outcome for a saved login, or the action's for a new one. */
  | { readonly kind: 'login-failed'; readonly outcome: Outcome<Login> }
  | { readonly kind: 'new-login-failed'; readonly made: Awaited<ReturnType<typeof create<Credential>>> }
  /**
   * The camera wasn't saved. `login` is the login this Save did save (new or changed), as the server has it now
   * (public fields): the form keeps it as the camera's login, and Try Again sends only the camera's part.
   */
  | { readonly kind: 'camera-failed'; readonly login: SavedLogin | null; readonly outcome: Outcome<Camera> }
  /** The camera changed elsewhere: Review Changes. `login` as for `camera-failed`. */
  | { readonly kind: 'camera-review'; readonly login: SavedLogin | null; readonly current: Item<Camera> }
  /**
   * The camera's answer was lost and the read after it couldn't tell what the camera has: the save couldn't be
   * confirmed. `login` as for `camera-failed`; Try Again sends only the camera's part.
   */
  | { readonly kind: 'camera-unconfirmed'; readonly login: SavedLogin | null }
  /** The sheet's scope ended (or access is being checked): nothing more was sent. */
  | { readonly kind: 'stopped' };

/** A login this Save saved: its ID and the item as the server answered (public fields). */
export type SavedLogin = { readonly id: string; readonly item: Item<Credential> };

type ConnectionSave = {
  /** The sheet's engine context (its scope). */
  readonly context: EngineContext;
  /** Whether the sheet's scope is alive: checked before the second request. */
  readonly alive: () => boolean;
  readonly client: CameraClient;
  /**
   * The saved logins: for each, the newest version the sheet has seen from any source (the mirror, a read, a PUT's
   * answer), so an older mirror entry arriving late is never taken for a change.
   */
  readonly logins: () => ReadonlyMap<string, Item<Credential>>;
  /** The camera's writer (the page's). */
  readonly camera: ItemWriter<Camera>;
  /** The form's draft, with what the form shows already put in it. */
  readonly draft: FormDraft<Camera>;
  readonly login: LoginPlan;
};

export async function saveConnection(save: ConnectionSave): Promise<ConnectionResult> {
  const { context, client, draft, login } = save;
  let saved: SavedLogin | null = null;

  if (login.kind === 'edit') {
    // Reviewed against what was shown: a login moved since then is never overwritten, even when its public fields
    // read the same (a password changed elsewhere moves only the version). Only a newer version is a change.
    const current = save.logins().get(login.id);
    if (!current) return { kind: 'login-gone' };
    if (current.version > login.seen.version) return { kind: 'login-review', current };
    const writer = new ItemWriter<Login>(credentialAdapter(client, login.id, () => save.logins().get(login.id) ?? null), context, login.seen);
    const outcome = await writer.save(writer.begin(), loginChange(login.username, login.password));
    if (outcome.kind === 'stopped') return { kind: 'stopped' };
    if (outcome.kind === 'review') return { kind: 'login-review', current: { version: outcome.current.version, value: publicLogin(outcome.current.value) } };
    if (outcome.kind === 'gone') return { kind: 'login-gone' };
    if (outcome.kind !== 'saved') return { kind: 'login-failed', outcome };
    saved = { id: login.id, item: { version: outcome.item.version, value: publicLogin(outcome.item.value) } };
  } else if (login.kind === 'new') {
    const body = credentialPut({ name: login.name, username: login.username }, login.password);
    const made = await create<Credential>(context, {
      target: { key: `credential/${login.id}`, href: '/settings/cameras', pages: [], setting: 'New camera login', name: login.name },
      confirms: (value: Credential) => login.password === '' && value.name === body.name && value.username === body.username,
      put: (signal) => itemOf(client.putCredential(login.id, body, { create: true }, signal)),
      read: (signal) => itemOf(client.credential(login.id, signal)),
    });
    if (made.kind === 'stopped') return { kind: 'stopped' };
    // Done, already there (a Save again after no answer), or no answer but the server has it under this ID: saved.
    const confirmed = made.kind === 'done' || made.kind === 'exists' ? made.value
      : made.kind === 'unclear' && made.observed && made.observed !== 'gone' ? made.observed : null;
    if (!confirmed) return { kind: 'new-login-failed', made };
    saved = { id: login.id, item: confirmed };
    draft.edit('credential_id', login.id);
  }

  // The camera's part only while the sheet's sign-in and page are still the ones that opened it.
  if (!save.alive()) return { kind: 'stopped' };
  if (!draft.dirty) return { kind: 'saved', camera: false };
  const outcome = await save.camera.save(draft.baseline, draft.change(), undefined, 'Connection');
  if (outcome.kind === 'saved') return { kind: 'saved', camera: true };
  if (outcome.kind === 'stopped' || outcome.kind === 'forbidden') return { kind: 'stopped' };
  if (outcome.kind === 'review') return { kind: 'camera-review', login: saved, current: outcome.current };
  if (outcome.kind === 'unclear') {
    // The answer was lost: what the read after it found decides what is said.
    const observed = outcome.observed;
    if (observed === null) return { kind: 'camera-unconfirmed', login: saved };
    if (observed !== 'gone') {
      const has = (value: Camera) => CONNECTION_FIELDS.every((key) => sameValue(connectionField(observed.value, key), connectionField(value, key)));
      if (has(draft.draft)) return { kind: 'saved', camera: true };
      if (!has(draft.baseline.value)) return { kind: 'camera-review', login: saved, current: observed };
    }
  }
  return { kind: 'camera-failed', login: saved, outcome };
}

const publicLogin = (value: Login): Credential => ({ name: value.name, username: value.username });

async function itemOf(request: ReturnType<CameraClient['credential']>) {
  const result = await request;
  return result.ok ? { ...result, value: { version: result.value.version, value: publicLogin(result.value.value) } } : result;
}
