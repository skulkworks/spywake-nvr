import { spawn, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';
import { published, RecorderFixture, root, until } from './fixture';

// Hearing a camera live in the Mac app: the numbers `sound.spec.ts` takes in the browser, from the same pretend camera.
// SW_SOUND_APP is a Debug build (…/Spywake.app); without it this is skipped. The app opens
// a window for half a minute, with the volume at 0: what is heard is read before the volume. SW_SOUND_KIND picks the format.
// With SW_SOUND_OUT the numbers go there as JSON.

const app = process.env.SW_SOUND_APP;
const kind = process.env.SW_SOUND_KIND ?? 'aac';
const PORT = 18_655;
let camera: ChildProcess | undefined, fixture: RecorderFixture | undefined, shown: ChildProcess | undefined;

type Part = { flashes: number[]; tones: number[]; late: number[]; apart: number[] };
type Report = { off: Part; on: Part; jumps: number; behind: number; volume: number; failure?: string };

const spread = (values: number[]) => {
  const sorted = [...values].sort((a, b) => a - b), at = (p: number) => Math.round((sorted[Math.floor((sorted.length - 1) * p)] ?? NaN) / 100) / 10;
  return { n: sorted.length, min: at(0), median: at(0.5), p95: at(0.95), max: at(1) };
};

test.afterAll(async () => {
  if (shown?.exitCode === null) shown.kill('SIGTERM');
  await fixture?.close();
  if (camera?.exitCode === null) {
    camera.kill('SIGTERM');
    await once(camera, 'exit');
  }
});

test('in the Mac app the sound goes with the picture, and the picture is as it was without it', async () => {
  test.skip(!app, 'SW_SOUND_APP names no app.');
  test.setTimeout(100_000);
  const url = `rtsp://127.0.0.1:${PORT}/${kind}`, out = join(tmpdir(), `sw-sound-app-${process.pid}.json`);
  camera = spawn('python3', ['-I', join(root, 'web/tests/e2e/soundcam.py'), String(PORT), join(root, '.tools/mediamtx-v1.22.1'), kind], { stdio: 'inherit' });
  await until(async () => (await published(url)) || undefined);
  fixture = await RecorderFixture.start(0, 'mixed', false, false, false, { analysis: process.env.SW_SOUND_BOXES === '1' });
  // One stream: with the display asleep the app never sees its first picture shown, and would wait to go from the small one to the full.
  await fixture.addCamera('Driveway', { main: url });
  const invitation = Buffer.from(JSON.stringify(await fixture.invitationPayload())).toString('base64');
  // In the background, so that nobody's window loses the keyboard. Its own window comes once it is opened again.
  shown = spawn('/usr/bin/open', ['-n', '-g', '-W', app!, '--args', '--fixture-grid', invitation, '--fixture-focus', '--fixture-sound', out, '-sound-volume', '0'], { stdio: 'ignore' });
  setTimeout(() => spawn('/usr/bin/open', ['-g', app!], { stdio: 'ignore' }), 3_000);
  await once(shown, 'exit');
  const report = JSON.parse(await readFile(out, 'utf8')) as Report;
  await rm(out);
  expect(report.failure).toBeUndefined();
  expect(report.volume).toBe(0);
  const { off, on } = report, first = on.flashes[0] - 5e5, last = on.flashes.at(-1)! + 5e5;
  const offsets = on.tones.filter((at) => at > first && at < last).map((at) => at - on.flashes.reduce((a, b) => (Math.abs(b - at) < Math.abs(a - at) ? b : a)))
    // A white picture that was passed over leaves its tone alone.
    .filter((apart) => Math.abs(apart) < 5e5);
  const picture = (part: Part) => ({ arrivalToDrawMs: spread(part.late), betweenMs: spread(part.apart), flashes: part.flashes.length });
  const summary = { kind, picture: { off: picture(off), on: picture(on) }, soundAfterPictureMs: spread(offsets), jumps: report.jumps, behindPictureMs: report.behind / 1000 };
  console.log(JSON.stringify(summary));
  if (process.env.SW_SOUND_OUT) await writeFile(process.env.SW_SOUND_OUT, JSON.stringify(summary, null, 1));
  expect(offsets.length).toBeGreaterThan(5);
  expect(summary.soundAfterPictureMs.median).toBeGreaterThan(-45);
  expect(summary.soundAfterPictureMs.median).toBeLessThan(250);
  expect(Math.abs(summary.picture.on.arrivalToDrawMs.median - summary.picture.off.arrivalToDrawMs.median)).toBeLessThan(35);
  expect(on.late.length).toBeGreaterThan(off.late.length * 0.95);
});
