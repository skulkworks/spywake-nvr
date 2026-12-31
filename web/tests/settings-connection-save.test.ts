// The Connection form's Save against a fake server: the login first, then the
// camera. Timing is proven with held answers (a promise the test lets go), never with load or wall-clock waits.
import { describe, expect, it } from 'vitest';
import cameraPut from '../../crates/sw-api/fixtures/camera-put.json';
import type { ApiError, Camera, Credential, Item_for_Camera, Item_for_Credential, PutCamera, PutCredential } from '../src/lib/sw/api';
import type { ErrorCode, Precondition, Result } from '../src/lib/sw/control';
import { cameraAdapter, CONNECTION_FIELDS, connectionField, setConnectionField, type CameraClient } from '../src/ui/settings/camera-writes';
import { saveConnection, type LoginPlan } from '../src/ui/settings/connection-save';
import { FormDraft, ItemWriter, Lifetime, type EngineContext, type Item } from '../src/ui/settings/engine';
import { Scope } from '../src/ui/settings/scope';

const CAMERA = '00000000-0000-4000-8000-000000000002';
const LOGIN = '00000000-0000-4000-8000-000000000005';
const NEW = '00000000-0000-4000-8000-000000000009';
const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const failed = (status: number, code: ErrorCode): Result<never> => {
  const error = { code, message: code } as ApiError;
  return { ok: false, kind: 'api', code, error, status };
};
const lost: Result<never> = { ok: false, kind: 'network', message: 'The connection was lost.' };

type Stored = { version: number; value: Credential; password?: string };

/** A camera and its logins on a fake server, with every request it was sent; answers can be held or lost. */
class Server implements CameraClient {
  camera_: { version: number; value: Camera } = { version: 4, value: { ...(structuredClone(cameraPut) as unknown as Camera), state: 'active', credential_id: LOGIN } };
  readonly logins = new Map<string, Stored>([[LOGIN, { version: 2, value: { name: 'Porch login', username: 'porch' }, password: 'saved-secret' }]]);
  readonly sent: string[] = [];
  readonly loginPuts: PutCredential[] = [];
  /** The next credential PUT's answer waits for this. */
  hold: Promise<void> | null = null;
  /** The next credential PUT commits and its answer is lost. */
  loseNext = false;
  /** Called as a credential PUT arrives. */
  arrived: (() => void) | null = null;
  /** The logins the mirror carries while it is held: the page hears of no change made after `holdMirror`. */
  heldMirror: ReadonlyMap<string, Item<Credential>> | null = null;
  /** The camera's next PUT: `commit-lost` changes the camera and loses the answer; `lost` loses it before the server. */
  cameraPut: 'answer' | 'commit-lost' | 'lost' = 'answer';
  /** Reads of the camera get no answer. */
  cameraUnreadable = false;

  camera = async (): Promise<Result<Item_for_Camera>> => {
    if (this.cameraUnreadable) return (this.sent.push('GET camera'), lost);
    return ok({ id: CAMERA, version: this.camera_.version, value: structuredClone(this.camera_.value) });
  };
  putCamera = async (_id: string, body: PutCamera, condition: Precondition): Promise<Result<Item_for_Camera>> => {
    this.sent.push('PUT camera');
    if (this.cameraPut === 'lost') return lost;
    if (!('match' in condition) || condition.match !== `"${this.camera_.version}"`) return failed(412, 'stale_version');
    this.camera_ = { version: this.camera_.version + 1, value: { ...this.camera_.value, ...body } as Camera };
    if (this.cameraPut === 'commit-lost') return lost;
    return this.camera();
  };
  credential = async (id: string, _signal?: AbortSignal): Promise<Result<Item_for_Credential>> => {
    this.sent.push('GET credential');
    const stored = this.logins.get(id);
    return stored ? ok({ id, version: stored.version, value: { ...stored.value } }) : failed(404, 'not_found');
  };
  putCredential = async (id: string, body: PutCredential, condition: Precondition, signal?: AbortSignal): Promise<Result<Item_for_Credential>> => {
    this.sent.push('PUT credential');
    this.loginPuts.push(structuredClone(body));
    this.arrived?.();
    const stored = this.logins.get(id);
    if ('create' in condition ? stored !== undefined : !stored || condition.match !== `"${stored.version}"`) return failed(412, 'stale_version');
    this.logins.set(id, { version: (stored?.version ?? 0) + 1, value: { name: body.name, username: body.username }, password: body.password ?? stored?.password });
    if (this.hold) {
      const held = this.hold;
      this.hold = null;
      await held;
      if (signal?.aborted) return lost;
    }
    if (this.loseNext) {
      this.loseNext = false;
      return lost;
    }
    return this.credential(id).then((result) => (this.sent.pop(), result));
  };

  /** The logins as the mirror would carry them (public fields only), or as they were when it was held. */
  mirror(): ReadonlyMap<string, Item<Credential>> {
    return this.heldMirror ?? this.current();
  }

  holdMirror() {
    this.heldMirror = this.current();
  }

  private current(): ReadonlyMap<string, Item<Credential>> {
    return new Map([...this.logins].map(([id, stored]) => [id, { version: stored.version, value: { ...stored.value } }]));
  }
}

const engine: EngineContext = { connected: () => true };

/** A camera page and a sheet it opened, inside a section lifetime; the camera writer belongs to the page. */
function setup(server: Server) {
  const section = new Lifetime();
  const page = new Scope(section);
  const sheet = page.child();
  const camera = new ItemWriter(cameraAdapter(server, CAMERA, () => null), page.context(engine), { version: server.camera_.version, value: structuredClone(server.camera_.value) });
  const draft = new FormDraft<Camera>(camera.begin(), CONNECTION_FIELDS, connectionField, setConnectionField);
  const run = (login: LoginPlan) => saveConnection({
    context: sheet.context(engine), alive: () => sheet.alive, client: server, logins: () => server.mirror(), camera, draft, login,
  });
  return { section, page, sheet, camera, draft, run };
}

const seen = (server: Server): Item<Credential> => server.mirror().get(LOGIN)!;

describe('the Connection form’s Save', () => {
  it('a saved login is changed, then the camera; an empty password is left out', async () => {
    const server = new Server();
    const { draft, run } = setup(server);
    draft.edit('endpoints.sub', 'rtsp://camera.example/sub2');
    const result = await run({ kind: 'edit', id: LOGIN, seen: seen(server), username: 'porch-2', password: '' });
    expect(result).toEqual({ kind: 'saved', camera: true });
    expect(server.loginPuts).toEqual([{ name: 'Porch login', username: 'porch-2' }]);
    expect(server.logins.get(LOGIN)?.password).toBe('saved-secret');
    expect(server.camera_.value.endpoints.sub).toBe('rtsp://camera.example/sub2');
  });

  it('the user name changed elsewhere while the sheet is open with only a new password typed: nothing is sent, and the review shows the new user name', async () => {
    const server = new Server();
    const { run } = setup(server);
    const shown = seen(server);
    // Another admin renames the user; the mirror delivers it before Save.
    server.logins.set(LOGIN, { ...server.logins.get(LOGIN)!, version: 3, value: { name: 'Porch login', username: 'porch-2' } });
    const result = await run({ kind: 'edit', id: LOGIN, seen: shown, username: 'porch', password: 'typed-secret' });
    expect(result).toEqual({ kind: 'login-review', current: { version: 3, value: { name: 'Porch login', username: 'porch-2' } } });
    expect(server.sent).toEqual([]);
    expect(JSON.stringify(result)).not.toContain('secret');
  });

  it('a change elsewhere that leaves the public fields as they were but moves the version is reviewed too', async () => {
    const server = new Server();
    const { run } = setup(server);
    const shown = seen(server);
    // Its password changed on another device: the version moves, the name and user name don't.
    server.logins.set(LOGIN, { ...server.logins.get(LOGIN)!, version: 3, password: 'their-secret' });
    const result = await run({ kind: 'edit', id: LOGIN, seen: shown, username: 'porch', password: 'typed-secret' });
    expect(result.kind).toBe('login-review');
    expect(server.sent).toEqual([]);
    expect(server.logins.get(LOGIN)?.password).toBe('their-secret');
  });

  it('the credential’s answer held, then camera B’s page opens (camera A’s page goes): camera A’s PUT is never sent', async () => {
    const server = new Server();
    const { page, draft, run } = setup(server);
    draft.edit('endpoints.main', 'rtsp://camera.example/new');
    let release!: () => void;
    server.hold = new Promise((done) => { release = done; });
    const arrived = new Promise<void>((done) => { server.arrived = done; });
    const saving = run({ kind: 'edit', id: LOGIN, seen: seen(server), username: 'porch-2', password: '' });
    await arrived;
    expect(server.sent).toEqual(['PUT credential']);
    page.end();
    release();
    expect((await saving).kind).toBe('stopped');
    expect(server.sent).toEqual(['PUT credential']);
    expect(server.camera_.version).toBe(4);
  });

  it('a new login with a typed password, and the sign-in ends while it is out: the camera’s part is never sent', async () => {
    const server = new Server();
    const { section, draft, run } = setup(server);
    draft.edit('endpoints.main', 'rtsp://camera.example/new');
    let release!: () => void;
    server.hold = new Promise((done) => { release = done; });
    const arrived = new Promise<void>((done) => { server.arrived = done; });
    const saving = run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    await arrived;
    section.end();
    release();
    expect((await saving).kind).toBe('stopped');
    expect(server.sent).toEqual(['PUT credential']);
    expect(server.camera_.version).toBe(4);
  });

  it('a new login’s PUT committed with its answer lost, then Save again: one login, under the attempt’s one ID, and the camera points at it', async () => {
    const server = new Server();
    const { draft, run } = setup(server);
    server.loseNext = true;
    // The follow-up read can't tell either: no answer to it.
    const read = server.credential;
    server.credential = async (id) => (server.sent.push('GET credential'), lost);
    const plan: LoginPlan = { kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' };
    const first = await run(plan);
    expect(first.kind).toBe('new-login-failed');
    expect(server.logins.has(NEW)).toBe(true);
    server.credential = read;
    // Save again: the same ID, so the server answers that it is there, and the camera is saved with it.
    const again = await run(plan);
    expect(again).toEqual({ kind: 'saved', camera: true });
    expect([...server.logins.keys()]).toEqual([LOGIN, NEW]);
    expect(server.camera_.value.credential_id).toBe(NEW);
    expect(draft.draft.credential_id).toBe(NEW);
  });

  it('the login saved and the camera not: the result names the saved login, so the sheet can say so and try the camera again', async () => {
    const server = new Server();
    const { draft, run } = setup(server);
    draft.edit('endpoints.main', 'rtsp://camera.example/new');
    server.putCamera = async () => (server.sent.push('PUT camera'), failed(422, 'invalid_value'));
    const result = await run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    expect(result.kind).toBe('camera-failed');
    if (result.kind === 'camera-failed') expect(result.login).toEqual({ id: NEW, item: { version: 1, value: { name: 'Yard login', username: 'yard' } } });
  });

  it('with the mirror held, a user-name-only edit while the password changed elsewhere is answered 412 and goes to review; it is never sent again by itself', async () => {
    const server = new Server();
    const { run } = setup(server);
    const shown = seen(server);
    server.holdMirror();
    // Another device sets a new password: only the version moves, and the page's mirror doesn't hear of it.
    server.logins.set(LOGIN, { ...server.logins.get(LOGIN)!, version: 3, password: 'their-secret' });
    const result = await run({ kind: 'edit', id: LOGIN, seen: shown, username: 'porch-2', password: '' });
    expect(result).toEqual({ kind: 'login-review', current: { version: 3, value: { name: 'Porch login', username: 'porch' } } });
    // One PUT (answered 412), then the read the review shows; no second PUT on the newer version.
    expect(server.sent).toEqual(['PUT credential', 'GET credential']);
    expect(server.logins.get(LOGIN)).toEqual({ version: 3, value: { name: 'Porch login', username: 'porch' }, password: 'their-secret' });
  });

  it('after a review from a direct read (version 3), the mirror’s older entry (version 2) is no change: the second Save is sent against version 3 and saves', async () => {
    const server = new Server();
    const { run } = setup(server);
    server.holdMirror();
    server.logins.set(LOGIN, { ...server.logins.get(LOGIN)!, version: 3, password: 'their-secret' });
    // The review showed the login from a direct read: version 3. The person took it, so the form is checked against it.
    const read = await server.credential(LOGIN);
    if (!read.ok) throw new Error('the read failed');
    const reviewed: Item<Credential> = { version: read.value.version, value: { name: read.value.value.name, username: read.value.value.username } };
    server.sent.length = 0;
    // The mirror still has version 2, older than what the sheet saw: not a change, so no review of stale fields.
    expect(server.mirror().get(LOGIN)?.version).toBe(2);
    const second = await run({ kind: 'edit', id: LOGIN, seen: reviewed, username: 'porch-2', password: '' });
    expect(second).toEqual({ kind: 'saved', camera: false });
    expect(server.sent).toEqual(['PUT credential']);
    expect(server.logins.get(LOGIN)).toEqual({ version: 4, value: { name: 'Porch login', username: 'porch-2' }, password: 'their-secret' });
  });

  it('leaving during New Login’s reconciliation read aborts that read, and nothing more is sent', async () => {
    const server = new Server();
    const { sheet, draft, run } = setup(server);
    draft.edit('endpoints.main', 'rtsp://camera.example/new');
    server.loseNext = true;
    let signal: AbortSignal | undefined;
    let reading!: () => void;
    const readArrived = new Promise<void>((done) => { reading = done; });
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    server.credential = async (_id, readSignal) => {
      server.sent.push('GET credential');
      signal = readSignal;
      reading();
      await held;
      return lost;
    };
    const saving = run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    try {
      await readArrived;
      sheet.end();
      expect(signal, 'the read was given the sheet’s signal').toBeDefined();
      expect(signal?.aborted, 'the read is aborted when the sheet goes').toBe(true);
    } finally {
      release();
    }
    expect((await saving).kind).toBe('stopped');
    expect(server.sent).toEqual(['PUT credential', 'GET credential']);
  });

  it('the login saved, the camera’s PUT committed and its answer lost: the read after it shows the new login, so the result is saved', async () => {
    const server = new Server();
    const { run } = setup(server);
    server.cameraPut = 'commit-lost';
    const result = await run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    expect(result).toEqual({ kind: 'saved', camera: true });
    expect(server.camera_.value.credential_id).toBe(NEW);
  });

  it('the camera’s PUT lost before the server: the read shows the camera as it was, so the camera wasn’t changed', async () => {
    const server = new Server();
    const { run } = setup(server);
    server.cameraPut = 'lost';
    const result = await run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    expect(result.kind).toBe('camera-failed');
    expect(server.camera_.value.credential_id).toBe(LOGIN);
  });

  it('the camera’s answer lost and the camera can’t be read: the save couldn’t be confirmed, and the saved login is named for Try Again', async () => {
    const server = new Server();
    const { run } = setup(server);
    server.cameraPut = 'commit-lost';
    server.cameraUnreadable = true;
    const result = await run({ kind: 'new', id: NEW, name: 'Yard login', username: 'yard', password: 'typed-secret' });
    expect(result).toEqual({ kind: 'camera-unconfirmed', login: { id: NEW, item: { version: 1, value: { name: 'Yard login', username: 'yard' } } } });
  });

  it('a late 403 to a sheet whose scope ended starts no access check', async () => {
    let checks = 0;
    const counting: EngineContext = { connected: () => true, forbidden: () => { checks++; } };
    const section = new Lifetime();
    const sheet = new Scope(section).child();
    const context = sheet.context(counting);
    context.forbidden?.();
    expect(checks).toBe(1);
    sheet.end();
    context.forbidden?.();
    expect(checks).toBe(1);
    expect(context.allowed?.()).toBe(false);
  });
});
