import { execFile, spawn } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { access, cp, mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { request } from 'node:https';
import { createConnection, createServer } from 'node:net';
import type { Server, Socket } from 'node:net';
import { basename, dirname, extname, join, resolve, sep } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';
import { promisify } from 'node:util';
import type { BrowserContext, Cookie, Page } from '@playwright/test';
import type { CameraState, Info, Invitation, IssuedToken, Item_for_Camera, Item_for_User, PutCamera, PutUser, RemovalCount, Status } from '../../src/lib/sw/api';

const execute = promisify(execFile);
export const root = fileURLToPath(new URL('../../../', import.meta.url));
const dist = join(root, 'web/dist');
const cache = join(root, 'web/.cache');
const hooks = 'test hooks: test-fixtures';
const embedded = 'web application: embedded';
const checkedBinaries = new Map<string, Promise<void>>();

async function requireFixtureBinary(binary: string, release: boolean) {
  const build = `SW_WEB_DIST=web/dist cargo build --locked${release ? ' --release' : ''} -j 6 -p sw-server --bin spywake --features web-ui,sw-serve/test-fixtures,sw-store/test-fixtures`;
  if (!(await readFile(binary)).includes(hooks)) throw new Error(`A fixture recorder is required. Run ${build}.`);
  const { stdout } = await execute(binary, ['--version']);
  const version = stdout.split(/\r?\n/);
  if (!version.includes(hooks)) throw new Error(`The recorder did not advertise test hooks. Run ${build}.`);
  if (!version.includes(embedded)) throw new Error(`The recorder did not embed the built application. Run ${build}.`);
}

export async function until<T>(fn: () => Promise<T | undefined>, timeout = 12_000, message = 'Timed out waiting for the local fixture to start.'): Promise<T> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await fn();
    if (value !== undefined) return value;
    await delay(100);
  }
  throw new Error(message);
}

async function freePort() {
  const socket = createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const address = socket.address();
  if (!address || typeof address === 'string') throw new Error('No loopback port assigned.');
  await new Promise<void>((done) => socket.close(() => done()));
  return address.port;
}

function listening(port: number) {
  return new Promise<boolean>((done) => {
    const socket = createConnection({ host: '127.0.0.1', port });
    socket.once('connect', () => { socket.destroy(); done(true); });
    socket.once('error', () => { socket.destroy(); done(false); });
  });
}

export function published(url: string) {
  const endpoint = new URL(url);
  return new Promise<boolean>((done) => {
    const socket = createConnection({ host: endpoint.hostname, port: Number(endpoint.port) });
    let text = '';
    const finish = (ready: boolean) => { socket.destroy(); done(ready); };
    socket.setTimeout(1_000, () => finish(false));
    socket.once('error', () => finish(false));
    socket.once('close', () => done(false));
    socket.on('data', (chunk) => {
      text += String(chunk);
      if (text.includes('\r\n')) finish(/^RTSP\/1\.0 200 /u.test(text));
    });
    socket.once('connect', () => socket.write(`DESCRIBE ${url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n`));
  });
}

async function stop(child?: ChildProcess) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const ended = once(child, 'exit');
  let escalate: ReturnType<typeof setTimeout> | undefined;
  let deadline: ReturnType<typeof setTimeout> | undefined;
  const timedOut = new Promise<never>((_, reject) => {
    escalate = setTimeout(() => {
      try {
        if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
      } catch (error) { reject(error); }
    }, 8_000);
    deadline = setTimeout(() => reject(new Error('A fixture child did not exit after shutdown.')), 10_000);
  });
  try {
    child.kill('SIGTERM');
    await Promise.race([ended, timedOut]);
  } finally {
    clearTimeout(escalate);
    clearTimeout(deadline);
  }
}

type TestCamera = { id: string; name: string; config: PutCamera };
type Mix = 'mixed' | 'h264' | 'h265' | 'h264-control' | 'all-hevc' | 'h264-vui' | 'camera-h264' | 'camera-hevc';
export type CaptureProperties = { codec: string; profile: string; width: number; height: number;
  fps: number; mean_bitrate_bps: number; largest_key_bytes: number };
export type ScriptedBox = {
  from_us: number; to_us: number;
  from: [number, number, number, number]; to: [number, number, number, number];
  confidence?: number;
  /** The class: 1 person (the default), 2 vehicle or 3 animal. */
  class?: number;
};

export class RecorderFixture {
  private service?: ChildProcess;
  private simulator?: ChildProcess;
  private discoverable?: ChildProcess;
  private discoveryPort?: number;
  rtspApprovalPort?: number;
  private directory: string;
  private trust!: Buffer;
  private admin!: IssuedToken;
  private errors = '';
  private simErrors = '';
  private startPort = 0;
  private storageId = '';
  /** Simulated sources and silent endpoints a test asked for, besides the fixture's own simulator; closed with it. */
  private extraSources: ChildProcess[] = [];
  private silentServers: { server: Server; sockets: Set<Socket> }[] = [];
  /** Every server and separate source child this fixture started, for `runningChildren`. */
  private readonly started = new Set<ChildProcess>();
  /** Starts under way (`startServer`, `separateSource`): `close` waits for them before it stops anything. */
  private readonly pending = new Set<Promise<unknown>>();
  /** A server child `startServer` is waiting on, not yet the fixture's `service`. */
  private startingServer: ChildProcess | null = null;
  private closing = false;
  /** Test switches for the server's environment (`SW_TEST_…`), given to `start`. */
  private serverEnv: Record<string, string> = {};
  private timedStills = true;
  private address = '127.0.0.1';
  origin = '';
  readonly cameras: TestCamera[] = [];
  captureProperties?: Record<string, CaptureProperties>;

  private constructor(directory: string, private readonly binary: string, private readonly privateCapture: boolean,
    private readonly analysis: boolean) {
    this.directory = directory;
  }

  static async start(count = 1, mix: Mix = 'mixed', discovery = false, release = false, inPhase = false,
    /** `timedStills` false: no full-size stills, which the server otherwise takes every 30 s, so a gap has only the small ones. */
    options?: { analysis?: boolean; serverEnv?: Record<string, string>; incidentStills?: boolean; timedStills?: boolean;
      /** An address of this Mac to listen on in place of the loopback one: only one that nothing but its own virtual machines reach. */
      address?: string }) {
    await access(join(dist, 'index.html'));
    const binary = join(resolve(root, process.env.CARGO_TARGET_DIR ?? 'target'), release ? 'release/spywake' : 'debug/spywake');
    if (!checkedBinaries.has(binary)) checkedBinaries.set(binary, requireFixtureBinary(binary, release));
    await checkedBinaries.get(binary);
    await mkdir(cache, { recursive: true });
    const fixture = new RecorderFixture(await mkdtemp(join(cache, 'r-')), binary, mix.startsWith('camera-'), options?.analysis ?? false);
    fixture.serverEnv = options?.serverEnv ?? {};
    fixture.timedStills = options?.timedStills ?? true;
    fixture.address = options?.address ?? '127.0.0.1';
    try {
      // A test server downloads no models, so Enhance's has to be there: SW_ENHANCE_PACKAGE is the folder fetch.sh made.
      const model = process.env.SW_ENHANCE_PACKAGE;
      if (model) await cp(resolve(root, model), join(fixture.directory, 'models/real-esrgan-x4plus', basename(model)), { recursive: true });
      if (discovery) await fixture.startDiscoveryCamera();
      await fixture.setup(count, mix, inPhase, options?.incidentStills ?? false);
      return fixture;
    } catch (error) {
      try { await fixture.close(); }
      catch (cleanup) { throw new AggregateError([error, cleanup], 'Recorder fixture startup and cleanup failed.'); }
      throw error;
    }
  }

  async signInLink() {
    const { stdout } = await execute(this.binary, ['--data-dir', this.directory, 'sign-in-link']);
    return stdout.trim();
  }

  private run(port: number) {
    this.service = this.spawnServer(port);
  }

  /** A server child on `port`, its errors kept in `errors`; the caller decides when it becomes `service`. */
  private spawnServer(port: number): ChildProcess {
    const env: NodeJS.ProcessEnv = { ...process.env,
      SW_TEST_DISCOVERY_WS: this.discoveryPort ? `127.0.0.1:${this.discoveryPort}` : '', SW_TEST_DISCOVERY_MS: '500',
      ...this.serverEnv };
    if (this.analysis) env.SW_TEST_ANALYSIS = '1';
    else delete env.SW_TEST_ANALYSIS;
    const child = spawn('nice', ['-n', '15', this.binary, '--data-dir', this.directory, 'run', '--listen', `${this.address}:${port}`],
      { stdio: ['ignore', 'ignore', this.privateCapture ? 'ignore' : 'pipe'], env });
    child.once('error', (error) => { this.errors += error.message; });
    child.stderr?.on('data', (chunk) => { this.errors = (this.errors + String(chunk)).slice(-6_000); });
    this.started.add(child);
    return child;
  }

  private async startDiscoveryCamera() {
    const camera = spawn('nice', ['-n', '15', 'python3', '-B', join(root, 'tools/fakecam/camera.py')], {
      stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, FAKECAM_USERNAME: 'fixture', FAKECAM_PASSWORD: 'fixture-secret' },
    });
    this.discoverable = camera;
    camera.once('error', (error) => { this.simErrors += error.message; });
    let output = '';
    camera.stdout.on('data', (chunk) => { output += String(chunk); });
    camera.stderr.on('data', (chunk) => { this.simErrors = (this.simErrors + String(chunk)).slice(-4_000); });
    const { ws, rtsp } = await until(async () => {
      if (!camera.pid || camera.exitCode !== null || camera.signalCode !== null) throw new Error('Discovery fixture exited. ' + this.simErrors);
      if (output.includes('\n')) return JSON.parse(output.split('\n')[0]) as { ws: number; rtsp: number };
    });
    this.discoveryPort = ws;
    this.rtspApprovalPort = rtsp;
  }

  private async setup(count: number, mix: string, inPhase: boolean, incidentStills: boolean) {
    const key = join(this.directory, 'tls-key.pem');
    const chain = join(this.directory, 'tls-chain.pem');
    await execute('openssl', [
      'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes',
      '-days', '2', '-subj', '/CN=Loopback fixture', '-addext', `subjectAltName=IP:${this.address}`,
      '-addext', 'extendedKeyUsage=serverAuth', '-addext', 'basicConstraints=critical,CA:FALSE',
      '-keyout', key, '-out', chain,
    ]);
    this.trust = await readFile(chain);
    this.run(0);
    const setup = await until(async () => {
      if (!this.service?.pid || this.service.exitCode !== null || this.service.signalCode !== null) throw new Error('Recorder exited during startup. ' + this.errors);
      try {
        await access(join(this.directory, 'control.sock'));
        const { stdout } = await execute(this.binary, ['--data-dir', this.directory, 'setup']);
        return JSON.parse(stdout) as { invitation: Invitation; certificate_sha256: string };
      } catch { return undefined; }
    });
    this.origin = setup.invitation.payload.origin;
    const endpoint = new URL(this.origin);
    if (endpoint.protocol !== 'https:' || endpoint.hostname !== this.address) throw new Error('Expected a loopback recorder origin.');
    this.startPort = Number(endpoint.port);
    this.admin = (await this.api<IssuedToken>('POST', '/pairings/redeem', {
      delivery: 'bearer', name: 'Test setup', code: setup.invitation.payload.code,
    }, {}, false)).value;
    if (this.analysis) {
      const info = (await this.api<Info>('GET', '/info')).value;
      if (!info.capabilities.includes('analysis.v1')) {
        throw new Error('Expected analysis.v1 to be advertised immediately when models are installed.');
      }
    }

    const footage = join(this.directory, 'synthetic-footage');
    await mkdir(footage);
    const storage = randomUUID();
    this.storageId = storage;
    await this.api('PUT', '/storage/' + storage,
      { name: 'Synthetic footage', directory: footage, purpose: 'footage', reserve_bytes: 0 },
      { 'If-None-Match': '*' });
    if (!count) return;

    const port = await freePort();
    this.simulator = spawn('nice', ['-n', '15', 'python3', '-B', join(dirname(fileURLToPath(import.meta.url)), 'camsim.py'),
      String(port), String(count), this.directory, mix, ...(inPhase ? ['--in-phase'] : [])], { stdio: ['ignore', 'ignore', this.privateCapture ? 'ignore' : 'pipe'] });
    this.simulator.once('error', (error) => { this.simErrors += error.message; });
    this.simulator.stderr?.on('data', (chunk) => { this.simErrors = (this.simErrors + String(chunk)).slice(-4_000); });
    await until(async () => {
      if (!this.simulator?.pid || this.simulator.exitCode !== null || this.simulator.signalCode !== null) throw new Error('Synthetic simulator exited. ' + this.simErrors);
      return await listening(port) ? true : undefined;
    }, this.privateCapture || mix === 'h264-control' || mix === 'h264-vui' ? 60_000 : 12_000);
    if (this.privateCapture) {
      this.captureProperties = JSON.parse(await readFile(join(this.directory, 'capture-properties.json'), 'utf8'));
    }
    for (let index = 1; index <= count; index++) {
      const id = randomUUID();
      const camera = this.privateCapture ? `cam${String(index).padStart(2, '0')}` : `Camera ${index}`;
      const base = `rtsp://127.0.0.1:${port}/cam${String(index).padStart(2, '0')}`;
      await until(async () => {
        const ready = await Promise.all([published(base + '/main'), published(base + '/sub')]);
        return ready.every(Boolean) ? true : undefined;
      });
      const settings: PutCamera['settings']['main'] = [
        { key: 'location_id', value: storage },
        { key: 'mode', value: incidentStills ? 'incidents' : this.privateCapture ? 'off' : 'continuous' },
      ];
      if (incidentStills) {
        settings.push({ key: 'pre_roll_us', value: 5_000_000 }, { key: 'post_roll_us', value: 10_000_000 });
      }
      const main = incidentStills ? [...settings, { key: 'timed_stills' as const, value: { every_s: 30 } }] : settings;
      const config: PutCamera = {
        // The timed-still worker encodes one image at a time. Use the 640 px source for both fixture streams so its 30-second ticks survive concurrent test load.
        name: camera, enabled: true, endpoints: { main: base + (incidentStills ? '/sub' : '/main'), sub: base + '/sub' },
        settings: { main: [...main, ...(this.timedStills ? [] : [{ key: 'timed_stills', value: { every_s: 0 } } as const])], sub: [...settings] },
      };
      await this.api('PUT', '/cameras/' + id, config, { 'If-None-Match': '*' });
      this.cameras.push({ id, name: camera, config });
    }
  }

  /** Scripts fake-detector boxes in `<data>/test-analysis.json` (used with `{ analysis: true }`). */
  async scriptAnalysis(entries: readonly ScriptedBox[]) {
    const part = join(this.directory, 'test-analysis.part');
    const path = join(this.directory, 'test-analysis.json');
    await writeFile(part, JSON.stringify(entries));
    await rename(part, path);
  }

  /** Makes each fake detection take `ms` (`<data>/test-analysis-delay-ms`), a slow server; null for none. */
  async delayAnalysis(ms: number | null) {
    const path = join(this.directory, 'test-analysis-delay-ms');
    if (ms === null) await rm(path, { force: true });
    else await writeFile(path, String(ms));
  }

  /**
   * Makes loading these fake models fail (`<data>/test-analysis-fail-load`, one `name@version` a line; every fake model
   * for `[]`), the detector down at its next load; null to load again.
   */
  async failAnalysisLoad(models: readonly string[] | null) {
    const path = join(this.directory, 'test-analysis-fail-load');
    if (models === null) await rm(path, { force: true });
    else await writeFile(path, models.map((model) => model + '\n').join(''));
  }

  /**
   * Makes every fake detector fail to load (`<data>/test-analysis-fail-load`, empty) or load again. Takes effect at the
   * next load: a model change (PUT /analysis) or a restart.
   */
  async failDetectorLoad(fail: boolean) {
    await this.failAnalysisLoad(fail ? [] : null);
  }

  diagnostics() {
    return { service: this.errors, simulator: this.simErrors, simulatorExit: this.simulator?.exitCode };
  }

  /**
   * Stops the server, as a server going away would (every socket closes, every request fails), and keeps its data;
   * `startServer` brings it back on the same port, so the page's origin and session still hold.
   */
  async stopServer() {
    await stop(this.service);
  }

  /** Runs `during` with the server frozen: its connections stay open and nothing answers on them. */
  async withServerFrozen(during: () => Promise<void>) {
    const { service } = this;
    if (!service) throw new Error('withServerFrozen: no server is running.');
    service.kill('SIGSTOP');
    try { await during(); } finally { service.kill('SIGCONT'); }
  }

  /**
   * Starts the server again after `stopServer`. Refused while the fixture's server still runs or
   * another start is under way: a second child could not bind the port, and the running one must
   * stay the fixture's to stop. The new child becomes the fixture's only once it answers; one that does not, or one
   * still starting when `close` is called, is stopped.
   */
  startServer(): Promise<void> {
    return this.track(this.startServerNow());
  }

  private async startServerNow() {
    if (this.closing) throw new Error('startServer: the fixture is closing.');
    if (this.startingServer) throw new Error('startServer: another start is under way (starting).');
    const running = this.service;
    if (running?.pid && running.exitCode === null && running.signalCode === null) throw new Error('startServer: the fixture’s server is still running.');
    const child = this.spawnServer(this.startPort);
    this.startingServer = child;
    try {
      await until(async () => {
        if (this.closing) throw new Error('startServer: the fixture closed during the start.');
        if (!child.pid || child.exitCode !== null || child.signalCode !== null) throw new Error('Recorder exited during start. ' + this.errors);
        try { return (await this.api<Info>('GET', '/info')).value; } catch { return undefined; }
      }, 30_000);
      if (this.closing) throw new Error('startServer: the fixture closed during the start.');
      this.service = child;
    } catch (error) {
      await stop(child);
      throw error;
    } finally {
      this.startingServer = null;
    }
  }

  /** Keeps `start` among the starts `close` waits for until it settles. */
  private track<T>(start: Promise<T>): Promise<T> {
    this.pending.add(start);
    const settled = () => { this.pending.delete(start); };
    start.then(settled, settled);
    return start;
  }

  async restart() {
    await stop(this.service);
    this.run(this.startPort);
    await until(async () => {
      if (!this.service?.pid || this.service.exitCode !== null || this.service.signalCode !== null) throw new Error('Recorder exited during restart. ' + this.errors);
      try { return (await this.api<Info>('GET', '/info')).value; } catch { return undefined; }
    });
  }

  async close() {
    // Starts under way first: each sees `closing`, stops what it spawned, and gives up.
    this.closing = true;
    await Promise.allSettled([...this.pending]);
    const cleanup = await Promise.allSettled([
      this.stallFootage(false), stop(this.service), stop(this.simulator), stop(this.discoverable),
      ...this.extraSources.map((source) => stop(source)),
      ...this.silentServers.map(({ server, sockets }) => new Promise<void>((done) => {
        for (const socket of sockets) socket.destroy();
        server.close(() => done());
      })),
    ]);
    await rm(this.directory, { recursive: true, force: true, maxRetries: 2, retryDelay: 50 });
    const failures = cleanup.flatMap((result) => result.status === 'rejected' ? [result.reason] : []);
    if (failures.length) throw new AggregateError(failures, 'Recorder fixture shutdown failed.');
  }

  /** The server and separate source children this fixture started that still run (the teardown test's check). */
  runningChildren(): ChildProcess[] {
    return [...this.started].filter((child) => child.pid && child.exitCode === null && child.signalCode === null);
  }

  async stallFootage(stall: boolean) {
    const marker = join(this.directory, 'fixture-footage-stall');
    if (stall) await writeFile(marker, '');
    else await rm(marker, { force: true });
  }

  async invitation(user?: string) { return (await this.invitationPayload(user)).code; }

  /** All of one, as an app takes it. */
  async invitationPayload(user = this.admin.item.value.user_id) {
    return (await this.api<Invitation>('POST', '/pairings', { user_id: user })).value.payload;
  }

  /**
   * A browser session cookie for the admin user, redeemed with cookie delivery outside any browser, so tests that
   * only need to be signed in spend one redemption per fixture (the recorder allows five a minute per address).
   */
  async sessionCookie(user?: string): Promise<Cookie> {
    const code = await this.invitation(user);
    const body = JSON.stringify({ delivery: 'cookie', name: 'Browser test', code });
    const value = await new Promise<string>((done, fail) => {
      const req = request(this.origin + '/v0/pairings/redeem', {
        method: 'POST', ca: this.trust, timeout: 4_000, headers: {
          Origin: this.origin, 'Idempotency-Key': randomUUID(),
          'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body),
        },
      }, (response) => {
        response.resume();
        const set = [response.headers['set-cookie'] ?? []].flat().join(';');
        const match = /(?:^|;\s*)__Host-sw_session=([^;]+)/.exec(set);
        if (response.statusCode !== 201 || !match) fail(new Error(`Cookie redemption returned HTTP ${response.statusCode}.`));
        else done(match[1]);
      });
      req.on('timeout', () => req.destroy(new Error('Recorder HTTP request timed out.')));
      req.on('error', fail);
      req.end(body);
    });
    return { name: '__Host-sw_session', value, domain: this.address, path: '/', expires: -1, httpOnly: true, secure: true, sameSite: 'Strict' };
  }

  /**
   * Adds a camera on the recorder with these endpoints (another camera's, a separate source's or a silent
   * endpoint's), recorded like the fixture's own cameras unless `mode` says `off` (live only, nothing recorded);
   * `subMode` sets the sub stream's own (the same by default). It joins `cameras` at the end.
   */
  async addCamera(name: string, endpoints: { main: string; sub?: string }, mode: 'continuous' | 'off' = 'continuous',
    subMode: 'continuous' | 'off' = mode) {
    const id = randomUUID();
    const settings = (value: 'continuous' | 'off') => [{ key: 'location_id', value: this.storageId }, { key: 'mode', value }] as const;
    // A camera's microphone is off unless whoever adds it says otherwise, and the specs about sound want it.
    const config: PutCamera = { name, enabled: true, sound: 'recorded', endpoints, settings: { main: [...settings(mode)], sub: [...settings(subMode)] } };
    await this.api('PUT', '/cameras/' + id, config, { 'If-None-Match': '*' });
    const camera = { id, name, config };
    this.cameras.push(camera);
    return camera;
  }

  /**
   * Removes a camera from the server and from `cameras`, as an admin's confirm does: the count of what goes
   * (`GET /cameras/{id}/removal`), then `POST /cameras/{id}/remove` with the camera's ETag. The camera leaves the
   * configuration at once; the server then deletes its footage and events.
   */
  async removeCamera(index: number) {
    const [camera] = this.cameras.splice(index, 1);
    const current = await this.api<Item_for_Camera>('GET', '/cameras/' + camera.id);
    await this.api<RemovalCount>('GET', `/cameras/${camera.id}/removal`);
    await this.api('POST', `/cameras/${camera.id}/remove`, undefined, { 'If-Match': current.etag ?? '' });
    return camera;
  }

  /** Sets a camera's state as Settings does: `PUT /cameras/{id}/state` with `state` alone, against its ETag. */
  async setCameraState(id: string, state: CameraState) {
    const current = await this.api<Item_for_Camera>('GET', '/cameras/' + id);
    await this.api('PUT', `/cameras/${id}/state`, { state }, { 'If-Match': current.etag ?? '' });
  }

  /** Copies the event and still reference to a time where this fixture has no footage, with `classes` in place of its own when given. */
  copyIncidentAt(source: string, start: number, classes?: readonly number[]): string {
    const id = randomUUID();
    const bytes = (uuid: string) => Buffer.from(uuid.replaceAll('-', ''), 'hex');
    const db = new DatabaseSync(join(this.directory, 'analysis.sqlite'));
    try {
      db.exec('PRAGMA busy_timeout = 2000; BEGIN IMMEDIATE');
      const inserted = db.prepare(`
        INSERT INTO incidents(uuid, run, camera, kind, start_us, end_us, activity_start_us, activity_end_us, snapshot_uuid, detector_ran)
        SELECT ?, run, camera, kind, ?, ? + 2000000, ?, ? + 1000000, snapshot_uuid, detector_ran
        FROM incidents WHERE uuid = ? RETURNING id
      `).get(bytes(id), start, start, start, start, bytes(source));
      if (!inserted) throw new Error('The source incident is missing from the synthetic fixture.');
      const own = db.prepare('INSERT INTO incident_classes(incident, class, parent) VALUES(?, ?, ?)');
      for (const code of classes ?? []) own.run(inserted.id, code, code >= 100 ? Math.floor(code / 100) : code);
      if (!classes) db.prepare(`
        INSERT INTO incident_classes(incident, class, parent)
        SELECT ?, class, parent FROM incident_classes WHERE incident = (SELECT id FROM incidents WHERE uuid = ?)
      `).run(inserted.id, bytes(source));
      db.exec('COMMIT');
      return id;
    } finally {
      db.close();
    }
  }

  /** `seconds` of movement from `startUs`, within one minute, across the top of the first camera's picture, as the server keeps it (`movement.sql`). */
  seedMovement(startUs: number, seconds: number) {
    const minute = Math.floor(startUs / 60_000_000) * 60_000_000;
    const entries = Array.from({ length: seconds }, (_, n) => {
      const entry = Buffer.alloc(31);
      entry[0] = (startUs - minute) / 1_000_000 + n;
      // Rows 1 and 2 of the 20x12 squares, whole.
      for (let square = 20; square < 60; square++) entry[1 + (square >> 3)] |= 1 << (square & 7);
      return entry;
    });
    const db = new DatabaseSync(join(this.directory, 'analysis.sqlite'));
    try {
      db.exec('PRAGMA busy_timeout = 5000');
      const { camera } = db.prepare('SELECT camera FROM incidents LIMIT 1').get() as { camera: string };
      db.prepare('INSERT INTO movement(camera, minute_us, seconds) VALUES(?, ?, ?)').run(camera, minute, Buffer.concat(entries));
    } finally {
      db.close();
    }
  }

  /** Plain motion at `start` in rows 5 and 6 of the 20x12 squares, whole, on the camera of the incident `source`. */
  seedMotion(source: string, start: number): string {
    const id = this.copyIncidentAt(source, start, []), grid = Buffer.alloc(30);
    for (let square = 100; square < 140; square++) grid[square >> 3] |= 1 << (square & 7);
    const db = new DatabaseSync(join(this.directory, 'analysis.sqlite'));
    try {
      db.exec('PRAGMA busy_timeout = 5000');
      db.prepare(`UPDATE incidents SET kind = 'motion', snapshot_uuid = NULL, motion_grid = ? WHERE uuid = ?`).run(grid, Buffer.from(id.replaceAll('-', ''), 'hex'));
      return id;
    } finally {
      db.close();
    }
  }

  /** The first camera's footage from `startUs` to `endUs`, both streams, in the archive's index only: nothing can play it. */
  async seedFootage(startUs: number, endUs: number) {
    const name = await until(async () => (await readdir(this.directory)).find((each) => /^archive-.*\.db$/.test(each)));
    const db = new DatabaseSync(join(this.directory, name));
    try {
      db.exec('PRAGMA busy_timeout = 30000');
      for (const stream of ['main', 'sub']) {
        const own = await until(async () => db.prepare(`
          SELECT stream AS name, format_id AS format FROM segments WHERE stream LIKE ? AND format_id IS NOT NULL LIMIT 1
        `).get(`%${this.cameras[0].id}%/${stream}`) as { name: string; format: number } | undefined, 40_000, `No ${stream} footage yet.`);
        db.prepare('INSERT INTO segments(stream, path, wall, rtp, clean, end_us, format_id) VALUES(?, ?, ?, 0, 1, ?, ?)')
          .run(own.name, `${own.name}/seeded.mp4`, startUs, endUs, own.format);
      }
    } finally {
      db.close();
    }
  }

  /**
   * Holds the analysis sweep as the camera removal tests do (`crates/sw-server/tests/api/removal.rs`, `SweepHold`): the
   * analysis store's write lock, so the sweep's delete of a removed camera's rows waits, fails and is tried again once
   * the lock goes. `incidents` counts a camera's incident rows as the hold sees them.
   */
  holdSweep() {
    const db = new DatabaseSync(join(this.directory, 'analysis.sqlite'));
    db.exec('BEGIN IMMEDIATE');
    return {
      incidents: (camera: string) => Number((db.prepare('SELECT count(*) AS n FROM incidents WHERE camera = ?').get(camera) as { n: number }).n),
      release: () => {
        db.exec('ROLLBACK');
        db.close();
      },
    };
  }

  /**
   * Takes the footage location away (its directory renamed, as a drive unplugged) or brings
   * it back, and waits until the server's status says so.
   */
  async footageAway(away: boolean) {
    const footage = join(this.directory, 'synthetic-footage');
    const unplugged = join(this.directory, 'synthetic-footage-unplugged');
    if (away) await rename(footage, unplugged);
    else await rename(unplugged, footage);
    await until(async () => {
      const status = (await this.api<Status>('GET', '/status')).value;
      return status.storage.some((space) => space.id === this.storageId && space.mounted === !away) ? true : undefined;
    }, 30_000, `The footage location did not become ${away ? 'away' : 'mounted'}.`);
  }

  /**
   * The next camera state change or removal commits and loses its answer (`fixture-lose-response`, test builds only):
   * the server holds the answer longer than any client waits, as a network that drops the reply would.
   */
  async loseNextResponse() {
    await writeFile(join(this.directory, 'fixture-lose-response'), '');
  }

  /**
   * Starts one simulated camera of its own, apart from the fixture's simulator, so a test can stop it without
   * touching any other camera. Only this fixture's process is stopped, by its handle; `close` stops it too. Given the
   * `port` of one stopped before, it starts again there, so the camera that used it finds its source back.
   */
  separateSource(at?: number, mix: 'h264' | 'h264-control' | 'h264-damaged' | 'all-hevc' = 'h264') {
    return this.track(this.separateSourceNow(at, mix));
  }

  private async separateSourceNow(at: number | undefined, mix: 'h264' | 'h264-control' | 'h264-damaged' | 'all-hevc') {
    if (this.closing) throw new Error('separateSource: the fixture is closing.');
    const port = at ?? await freePort();
    const directory = await mkdtemp(join(this.directory, 'source-'));
    // Closed while the port and folder were set up: nothing is started.
    if (this.closing) throw new Error('separateSource: the fixture closed during the start.');
    let errors = '';
    const child = spawn('nice', ['-n', '15', 'python3', '-B', join(dirname(fileURLToPath(import.meta.url)), 'camsim.py'),
      String(port), '1', directory, mix], { stdio: ['ignore', 'ignore', 'pipe'] });
    this.started.add(child);
    this.extraSources.push(child);
    child.once('error', (error) => { errors += error.message; });
    child.stderr?.on('data', (chunk) => { errors = (errors + String(chunk)).slice(-4_000); });
    const base = `rtsp://127.0.0.1:${port}/cam01`;
    await until(async () => {
      if (this.closing) throw new Error('separateSource: the fixture closed during the start.');
      if (!child.pid || child.exitCode !== null || child.signalCode !== null) throw new Error('Separate source exited. ' + errors);
      const ready = await Promise.all([published(base + '/main'), published(base + '/sub')]);
      return ready.every(Boolean) ? true : undefined;
    });
    return { port, endpoints: { main: base + '/main', sub: base + '/sub' }, stop: () => stop(child) };
  }

  /** A loopback endpoint that accepts connections and never answers, so a camera there stays connecting. */
  async silentEndpoint() {
    const sockets = new Set<Socket>();
    const server = createServer((socket) => {
      sockets.add(socket);
      socket.on('error', () => {});
      socket.once('close', () => sockets.delete(socket));
    }).listen(0, '127.0.0.1');
    await once(server, 'listening');
    this.silentServers.push({ server, sockets });
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('No loopback port assigned.');
    const base = `rtsp://127.0.0.1:${address.port}/silent`;
    return { main: base + '/main', sub: base + '/sub' };
  }

  /**
   * Waits until a still of camera `index` can be read (`GET /cameras/{id}/picture` at its newest stored time). Picture
   * reads answer 503 until the server's first look at its image directory after it starts,
   * so a test whose first page shows stills (Settings → Cameras) waits for this and the page never meets that start-up
   * 503. Needs `{ analysis: true }`.
   */
  async picturesReadable(index = 0, timeout = 60_000) {
    const id = this.cameras[index].id;
    await until(async () => {
      const now = (await this.api<Info>('GET', '/info')).value.now_us;
      const times = (await this.api<{ times_us: number[] }>('GET', `/cameras/${id}/pictures?start_us=${now - 600_000_000}&end_us=${now}&limit=500`)).value.times_us;
      if (!times.length) return undefined;
      const status = await new Promise<number>((done, fail) => {
        const req = request(`${this.origin}/v0/cameras/${id}/picture?at_us=${times[times.length - 1]}&tolerance_us=0`, {
          ca: this.trust, timeout: 4_000, headers: { Authorization: 'Bearer ' + this.admin.token },
        }, (response) => {
          response.resume();
          done(response.statusCode ?? 0);
        });
        req.on('timeout', () => req.destroy(new Error('Recorder HTTP request timed out.')));
        req.on('error', fail);
        req.end();
      });
      return status === 200 ? true : undefined;
    }, timeout, 'No still of the camera became readable.');
  }

  async user(id: string, value: PutUser, match?: string) {
    return this.api<Item_for_User>('PUT', '/users/' + id, value, match ? { 'If-Match': match } : { 'If-None-Match': '*' });
  }

  async rename(index: number, name: string) {
    await this.updateCamera(index, { name });
  }

  /**
   * Sets the recording mode of both streams of camera `index`, or the small one's to `small`. The camera stays enabled, so its video still arrives:
   * with `{ analysis: true }` the server keeps storing its preview pictures (the stills) while nothing is recorded.
   */
  async setRecordingMode(index: number, mode: 'continuous' | 'off', small: 'continuous' | 'off' = mode) {
    const { id, config } = this.cameras[index];
    const settings = (mode: 'continuous' | 'off') => [{ key: 'location_id', value: this.storageId }, { key: 'mode', value: mode }] as const;
    // The full-size stills stay as the fixture set them.
    const main = [...settings(mode), ...config.settings.main.filter((s) => s.key === 'timed_stills')];
    const next: PutCamera = { ...config, settings: { main, sub: [...settings(small)] } };
    const current = await this.api<Item_for_Camera>('GET', '/cameras/' + id);
    await this.api('PUT', '/cameras/' + id, next, { 'If-Match': current.etag ?? '' });
    this.cameras[index] = { ...this.cameras[index], config: next };
  }

  async updateCamera(index: number, update: Pick<Partial<PutCamera>, 'name' | 'enabled' | 'endpoints'>) {
    const { id, config } = this.cameras[index];
    const current = await this.api<Item_for_Camera>('GET', '/cameras/' + id);
    await this.api('PUT', '/cameras/' + id, { ...config, ...update }, { 'If-Match': current.etag ?? '' });
  }

  api<T = unknown>(method: string, path: string, value?: unknown, headers: Record<string, string> = {}, auth = true) {
    const body = value === undefined ? undefined : JSON.stringify(value);
    return new Promise<{ value: T; etag?: string }>((done, fail) => {
      const req = request(this.origin + '/v0' + path, {
        method, ca: this.trust, timeout: 4_000, headers: {
          ...(auth ? { Authorization: 'Bearer ' + this.admin.token } : {}),
          ...(method === 'POST' ? { 'Idempotency-Key': randomUUID() } : {}),
          ...(body ? { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) } : {}),
          ...headers,
        },
      }, (response) => {
        const data: Buffer[] = [];
        response.on('data', (chunk: Buffer) => data.push(chunk));
        response.on('error', fail);
        response.on('end', () => {
          const status = response.statusCode ?? 0;
          const json = Buffer.concat(data).toString();
          if (status < 200 || status >= 300) return fail(new Error(`${method} ${path} returned HTTP ${status}.`));
          try { done({ value: json ? JSON.parse(json) as T : undefined as T, etag: response.headers.etag }); }
          catch (error) { fail(error); }
        });
      });
      req.on('timeout', () => req.destroy(new Error('Recorder HTTP request timed out.')));
      req.on('error', fail);
      req.end(body);
    });
  }
}

const contentTypes: Record<string, string> = {
  '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml',
  '.png': 'image/png', '.ico': 'image/vnd.microsoft.icon', '.webmanifest': 'application/manifest+json',
};

export async function useLoopbackApp(context: BrowserContext, origin: string, comparisonBundle?: string) {
  // Only the intercepted comparison documents need the Chromium permission.
  if (comparisonBundle && context.browser()?.browserType().name() === 'chromium') {
    await context.grantPermissions(['local-network-access'], { origin });
  }
  await context.route('**/*', async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort();
    if (!comparisonBundle || (url.pathname !== '/' && !url.pathname.startsWith('/assets/'))) return route.continue();
    const pathname = decodeURIComponent(url.pathname);
    const file = pathname === '/' ? join(comparisonBundle, 'index.html') : resolve(comparisonBundle, '.' + pathname);
    if (!file.startsWith(comparisonBundle + sep)) { await route.fulfill({ status: 404 }); return; }
    try {
      await route.fulfill({
        status: 200, body: await readFile(file), contentType: contentTypes[extname(file)],
        headers: {
          'Content-Security-Policy': `default-src 'none'; script-src 'self'; worker-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'`,
          'X-Content-Type-Options': 'nosniff',
          'Cross-Origin-Opener-Policy': 'same-origin',
          'Cross-Origin-Resource-Policy': 'same-origin',
          'Referrer-Policy': 'same-origin',
        },
      });
    } catch { await route.fulfill({ status: 404 }); }
  });
}

export async function signIn(page: Page, origin: string, invitation: string, name = 'Browser test') {
  const document = await page.goto(origin + '/#diagnostics');
  await page.getByLabel('Invitation').fill(invitation);
  await page.getByLabel('Device name').fill(name);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.getByRole('button', { name: 'Sign out' }).waitFor({ timeout: 8_000 });
  return document;
}
