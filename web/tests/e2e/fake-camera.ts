import { spawn, type ChildProcess } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import type { PutCamera } from '../../src/lib/sw/api';
import { type RecorderFixture, root, until } from './fixture';

/** One loopback fake camera with management, started with `fault` (or none); its ports come on its first line. */
async function fakeCamera(fault?: string, extra: string[] = []): Promise<{ process: ChildProcess; http: number; rtsp: number }> {
  const camera = spawn('nice', ['-n', '15', 'python3', '-B', join(root, 'tools/fakecam/camera.py'), ...(fault ? ['--fault', fault] : []), ...extra], {
    stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, FAKECAM_USERNAME: 'fixture', FAKECAM_PASSWORD: 'fixture-secret' },
  });
  let output = '';
  let errors = '';
  camera.stdout.on('data', (chunk) => { output += String(chunk); });
  camera.stderr.on('data', (chunk) => { errors = (errors + String(chunk)).slice(-4_000); });
  const ports = await until(async () => {
    if (camera.exitCode !== null || camera.signalCode !== null) throw new Error('The fake camera exited. ' + errors);
    if (output.includes('\n')) return JSON.parse(output.split('\n')[0]) as { http: number; rtsp: number };
  });
  return { process: camera, ...ports };
}

/**
 * A camera on `fixture` on a new fake camera with `fault` (its process added to `fakes`), with its own login (a
 * refusal counted for one never stops another). `main`: another source for its main stream.
 */
export async function addFakeCamera(fixture: RecorderFixture, fakes: ChildProcess[], name: string, fault?: string, extra: string[] = [], main?: string) {
  const fake = await fakeCamera(fault, extra);
  fakes.push(fake.process);
  const login = randomUUID();
  await fixture.api('PUT', '/credentials/' + login, { name: `${name} login`, username: 'fixture', password: 'fixture-secret' }, { 'If-None-Match': '*' });
  const id = randomUUID();
  const stream = (subtype: number) => `rtsp://127.0.0.1:${fake.rtsp}/cam/realmonitor?channel=1&subtype=${subtype}`;
  const off = [{ key: 'mode', value: 'off' }] as const;
  const config: PutCamera = {
    name, enabled: true, credential_id: login,
    management: { url: `http://127.0.0.1:${fake.http}/onvif/device_service`, driver: 'dahua' },
    endpoints: { main: main ?? stream(0), sub: stream(1) },
    settings: { main: [...off], sub: [...off] },
  };
  await fixture.api('PUT', '/cameras/' + id, config, { 'If-None-Match': '*' });
  return id;
}
