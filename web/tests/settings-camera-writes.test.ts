// The camera page's writes against a fake server keeping the fixture
// camera and its login: Rename, the Connection form (sent whole from the authoritative item, reviewed on a 412) and the
// login, whose password left empty is left out of the PUT, so the server keeps the saved one.
import { describe, expect, it } from 'vitest';
import cameraPut from '../../crates/sw-api/fixtures/camera-put.json';
import credentialFixture from '../../crates/sw-api/fixtures/credential-put.json';
import type { ApiError, Camera, Credential, Item_for_Camera, Item_for_Credential, PutCamera, PutCredential } from '../src/lib/sw/api';
import type { Precondition, Result } from '../src/lib/sw/control';
import {
  cameraAdapter, cameraEventsChange, cameraPut as cameraPutBody, CONNECTION_FIELDS, connectionField, credentialAdapter, credentialPut, loginChange, renameChange,
  setConnectionField, soundChange, typedManagement, type CameraClient,
} from '../src/ui/settings/camera-writes';
import { FormDraft, ItemWriter, type EngineContext } from '../src/ui/settings/engine';

const ID = '00000000-0000-4000-8000-000000000002';
const LOGIN = '00000000-0000-4000-8000-000000000005';
const stale = (version: number): Result<never> => {
  const error: ApiError = { code: 'stale_version', message: 'Changed.', current_version: version };
  return { ok: false, kind: 'api', code: 'stale_version', error, status: 412 };
};
const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });

/** The fixture camera and a login on a fake server, with the bodies it was sent. */
class Server implements CameraClient {
  camera_: { version: number; value: Camera } = { version: 4, value: { ...(structuredClone(cameraPut) as unknown as Camera), state: 'hidden' } };
  login: { version: number; value: Credential; password: string } = { version: 2, value: { name: 'Lorex cameras', username: 'admin' }, password: 'saved-secret' };
  readonly cameraPuts: PutCamera[] = [];
  readonly loginPuts: PutCredential[] = [];

  camera = async (): Promise<Result<Item_for_Camera>> => ok({ id: ID, version: this.camera_.version, value: structuredClone(this.camera_.value) });
  putCamera = async (_id: string, body: PutCamera, condition: Precondition): Promise<Result<Item_for_Camera>> => {
    this.cameraPuts.push(structuredClone(body));
    if (!('match' in condition) || condition.match !== `"${this.camera_.version}"`) return stale(this.camera_.version);
    const { enabled: _, ...rest } = body as PutCamera & { enabled?: boolean };
    this.camera_ = { version: this.camera_.version + 1, value: { ...this.camera_.value, ...rest, enabled: body.state !== 'disabled' } as Camera };
    return this.camera();
  };
  credential = async (): Promise<Result<Item_for_Credential>> => ok({ id: LOGIN, version: this.login.version, value: { ...this.login.value } });
  putCredential = async (_id: string, body: PutCredential, condition: Precondition): Promise<Result<Item_for_Credential>> => {
    this.loginPuts.push(structuredClone(body));
    if (!('match' in condition) || condition.match !== `"${this.login.version}"`) return stale(this.login.version);
    this.login = { version: this.login.version + 1, value: { name: body.name, username: body.username }, password: body.password ?? this.login.password };
    return this.credential();
  };
}

const context: EngineContext = { connected: () => true };

describe('the camera’s PUT', () => {
  it('carries its whole writable value, its state and no `enabled`', () => {
    const body = cameraPutBody({ ...(cameraPut as unknown as Camera), state: 'hidden' });
    expect(body).toEqual({ ...cameraPut, enabled: undefined, state: 'hidden' });
    expect('enabled' in body).toBe(false);
    expect('camera_events' in body).toBe(false);
  });

  it('preserves camera_events when present on the camera', () => {
    const body = cameraPutBody({ ...(cameraPut as unknown as Camera), state: 'active', camera_events: 'hint' });
    expect(body.camera_events).toBe('hint');
  });

  it('turns the camera’s sound on and off, and saving anything else keeps it', async () => {
    const server = new Server();
    const save = async (change: Parameters<ItemWriter<Camera>['save']>[1]) => {
      const writer = new ItemWriter(cameraAdapter(server, ID, () => null), context, { version: server.camera_.version, value: server.camera_.value });
      expect((await writer.save(writer.begin(), change)).kind).toBe('saved');
      return server.cameraPuts.at(-1)!;
    };
    expect('sound' in await save(renameChange('Drive'))).toBe(false);
    expect((await save(soundChange('live'))).sound).toBe('live');
    expect((await save(renameChange('Gate'))).sound).toBe('live');
    expect((await save({ fields: ['endpoints.main'], apply: (value) => setConnectionField(value, 'endpoints.main', 'rtsp://camera.example/new') })).sound).toBe('live');
    expect((await save(soundChange('off'))).sound).toBe('off');
    // One this client doesn't know is left as the server has it.
    expect('sound' in cameraPutBody({ ...server.camera_.value, sound: 'recorded' })).toBe(false);
  });
});

describe('Rename', () => {
  it('sends the new name on the item as the server has it, and a change elsewhere to anything else is sent once more', async () => {
    const server = new Server();
    const writer = new ItemWriter(cameraAdapter(server, ID, () => null), context, { version: 4, value: server.camera_.value });
    const baseline = writer.begin();
    // Another device changed the sub address meanwhile.
    server.camera_ = { version: 5, value: { ...server.camera_.value, endpoints: { ...server.camera_.value.endpoints, sub: 'rtsp://camera.example/other' } } };
    const outcome = await writer.save(baseline, renameChange('Front gate'));
    expect(outcome.kind).toBe('saved');
    expect(server.camera_.value.name).toBe('Front gate');
    expect(server.camera_.value.endpoints.sub).toBe('rtsp://camera.example/other');
    expect(server.camera_.value.state).toBe('hidden');
  });
});

describe('the Connection form', () => {
  const form = (server: Server) => {
    const writer = new ItemWriter(cameraAdapter(server, ID, () => null), context, { version: server.camera_.version, value: server.camera_.value });
    return { writer, draft: new FormDraft<Camera>(writer.begin(), CONNECTION_FIELDS, connectionField, setConnectionField) };
  };

  it('sends the edited fields on the whole item, keeping its name, state, preset and own settings', async () => {
    const server = new Server();
    const { writer, draft } = form(server);
    draft.edit('endpoints.sub', 'rtsp://camera.example/sub2');
    draft.edit('management', typedManagement('dahua', ' https://camera.example/ '));
    expect(draft.edited).toEqual(['endpoints.sub', 'management']);
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('saved');
    expect(server.cameraPuts[0]).toEqual({
      ...cameraPutBody(server.camera_.value), endpoints: { main: 'rtsp://camera.example/main', sub: 'rtsp://camera.example/sub2' },
      management: { driver: 'dahua', url: 'https://camera.example/' },
    });
    expect(server.cameraPuts[0].state).toBe('hidden');
    expect(server.cameraPuts[0].settings).toEqual(cameraPut.settings);
  });

  it('a 412 on Save goes to review, even when another field changed, and sends nothing more', async () => {
    const server = new Server();
    const { writer, draft } = form(server);
    draft.edit('endpoints.main', 'rtsp://camera.example/new');
    server.camera_ = { version: 5, value: { ...server.camera_.value, name: 'Renamed elsewhere' } };
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('review');
    expect(server.cameraPuts).toHaveLength(1);
    expect(server.camera_.value.endpoints.main).toBe('rtsp://camera.example/main');
  });
});

describe('the login', () => {
  it('a password left empty is left out, so the server keeps the saved one; a typed one is sent', () => {
    expect(credentialPut({ name: 'Gate', username: 'admin' }, '')).toEqual({ name: 'Gate', username: 'admin' });
    expect(credentialPut({ name: 'Gate', username: 'admin' }, 'new-secret')).toEqual({ name: 'Gate', username: 'admin', password: 'new-secret' });
    expect(Object.keys(credentialFixture).sort()).toContain('password');
  });

  it('the connection password left empty keeps it: a new user name is saved and the saved password stays', async () => {
    const server = new Server();
    const writer = new ItemWriter(credentialAdapter(server, LOGIN, () => null), context, { version: 2, value: server.login.value });
    const outcome = await writer.save(writer.begin(), loginChange('viewer', ''));
    expect(outcome.kind).toBe('saved');
    expect(server.loginPuts).toEqual([{ name: 'Lorex cameras', username: 'viewer' }]);
    expect(server.login.password).toBe('saved-secret');
    // The value the writer keeps never holds a password.
    expect(JSON.stringify(writer.item)).not.toContain('secret');
  });

  it('a typed password is sent, and after a 412 it is never sent again by itself', async () => {
    const server = new Server();
    const writer = new ItemWriter(credentialAdapter(server, LOGIN, () => null), context, { version: 2, value: server.login.value });
    const typed = await writer.save(writer.begin(), loginChange('admin', 'fresh'));
    expect(typed.kind).toBe('saved');
    expect(server.loginPuts.at(-1)).toEqual({ name: 'Lorex cameras', username: 'admin', password: 'fresh' });
    expect(server.login.password).toBe('fresh');
    // The password is write-only: neither the outcome nor the writer keeps what was typed.
    expect(JSON.stringify(typed)).not.toContain('fresh');
    expect(JSON.stringify(writer.item)).not.toContain('fresh');
    expect(JSON.stringify(writer.shown)).not.toContain('fresh');
    const baseline = writer.begin();
    server.login = { ...server.login, version: server.login.version + 1, value: { ...server.login.value, name: 'Renamed' } };
    const again = await writer.save(baseline, loginChange('admin', 'other'));
    expect(again.kind).toBe('review');
    if (again.kind === 'review') expect(again.replaced).toEqual(['password']);
    expect(JSON.stringify(again)).not.toContain('other');
    expect(server.login.password).toBe('fresh');
  });
});

describe('Camera’s own events', () => {
  it('saves camera_events alone without conflicting on an unrelated rename', async () => {
    const server = new Server();
    server.camera_ = { version: 4, value: { ...server.camera_.value, camera_events: 'off' } };
    const writer = new ItemWriter(cameraAdapter(server, ID, () => null), context, { version: 4, value: server.camera_.value });
    const baseline = writer.begin();
    server.camera_ = { version: 5, value: { ...server.camera_.value, name: 'Side yard' } };
    const outcome = await writer.save(baseline, cameraEventsChange('incidents'));
    expect(outcome.kind).toBe('saved');
    expect(server.camera_.value.camera_events).toBe('incidents');
    expect(server.camera_.value.name).toBe('Side yard');
  });
});
