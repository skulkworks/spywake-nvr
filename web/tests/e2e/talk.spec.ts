import { spawn, type ChildProcess } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { access, mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { SpeakerHealth, Talk } from '../../src/lib/sw/api';
import { addFakeCamera } from './fake-camera';
import { published, RecorderFixture, root, until, useLoopbackApp } from './fixture';

// Talking through a camera in Chrome, against the fixture server and the pretend camera, which writes
// down what its speaker is sent and plays nothing. Its main stream is `soundcam.py`'s, so that there is something to hear, unheard: the browser is muted. The microphone is a note made in the page: no real one is ever opened.
// With SW_TALK_SHOTS a folder, pictures of each state go there.
//
// Needs ffmpeg and .tools/mediamtx-v1.22.1 (`python3 tools/camsim/camsim.py` fetches it).

const shots = process.env.SW_TALK_SHOTS;
const shot = async (page: Page, name: string) => {
  if (!shots) return;
  // Colours take a moment to change.
  await page.waitForTimeout(250);
  await page.screenshot({ path: join(shots, `${name}.png`) });
};
const MEDIAMTX = join(root, '.tools/mediamtx-v1.22.1');
const NOTE = 1_000;
type Microphones = { opened: number; live: number };

let fixture: RecorderFixture;
let directory: string, log: string, camera: string, sam: string;
const fakes: ChildProcess[] = [], contexts: BrowserContext[] = [];
const cookies = new Map<string | undefined, Cookie>();

/** Whoever is signed in, on a page whose microphone is an oscillator. */
async function person(browser: Browser, user?: string, phone = false) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, ...(phone ? { viewport: { width: 375, height: 760 }, deviceScaleFactor: 2, hasTouch: true, isMobile: true } : { viewport: { width: 1280, height: 720 } }) });
  contexts.push(context);
  await useLoopbackApp(context, fixture.origin);
  // One sign-in each: the server takes only a few in a minute.
  const cookie = cookies.get(user) ?? await fixture.sessionCookie(user);
  cookies.set(user, cookie);
  await context.addCookies([cookie]);
  await context.grantPermissions(['microphone'], { origin: fixture.origin });
  await context.addInitScript((note) => {
    const microphones: Microphones = { opened: 0, live: 0 };
    Object.assign(window, { microphones });
    navigator.mediaDevices.getUserMedia = async () => {
      const context = new AudioContext(), tone = new OscillatorNode(context, { frequency: note }), out = context.createMediaStreamDestination();
      tone.connect(new GainNode(context, { gain: 0.3 })).connect(out);
      tone.start();
      microphones.opened++;
      microphones.live++;
      const [track] = out.stream.getTracks(), stop = track.stop.bind(track);
      track.stop = () => {
        if (track.readyState === 'live') microphones.live--;
        stop();
        void context.close();
      };
      return out.stream;
    };
  }, NOTE);
  return context.newPage();
}
const microphones = (page: Page) => page.evaluate(() => ({ ...(window as unknown as { microphones: Microphones }).microphones }));
/** How loud the camera is on this page: null while it isn't heard. */
const heard = (page: Page) => page.evaluate(() => (window as unknown as { swHearing?: { gain: GainNode } }).swHearing?.gain.gain.value ?? null);
const button = (page: Page) => page.getByRole('button', { name: 'Talk', exact: true });
const bar = (page: Page) => page.locator('[data-talk-bar]');
const hold = (page: Page) => page.locator('[data-talk-hold]');

/** The packets each talk's connection brought to the camera's speaker, as samples (G.711 A-law, 8,000 a second). */
async function spoken(): Promise<Float32Array[]> {
  const lines = (await readFile(log, 'utf8')).split('\n').slice(0, -1).map((line) => JSON.parse(line) as { connection: number; packet?: string });
  const talks = new Map<number, number[]>();
  for (const { connection, packet } of lines) {
    if (!packet) continue;
    const samples = talks.get(connection) ?? [];
    talks.set(connection, samples);
    for (const byte of Buffer.from(packet, 'hex').subarray(12)) {
      const a = byte ^ 0x55, step = (a >> 4) & 7, part = (a & 15) * 16 + 8;
      samples.push(((a & 128) === 0 ? -1 : 1) * (step === 0 ? part : (part + 256) << (step - 1)) / 32_768);
    }
  }
  return [...talks.values()].map((samples) => Float32Array.from(samples));
}
/** For how many seconds a note is what is heard. */
function seconds(samples: Float32Array, note: number) {
  const PART = 400;
  let parts = 0;
  for (let from = 0; from + PART <= samples.length; from += PART) {
    let re = 0, im = 0, all = 0;
    for (let i = 0; i < PART; i++) {
      const sample = samples[from + i], turn = (2 * Math.PI * note * i) / 8_000;
      re += sample * Math.cos(turn);
      im += sample * Math.sin(turn);
      all += sample * sample;
    }
    if (all > 0.1 && (2 * (re * re + im * im)) / PART / all > 0.8) parts++;
  }
  return (parts * PART) / 8_000;
}

test.beforeAll(async ({ browserName }) => {
  test.skip(browserName !== 'chromium', 'WebKit under Playwright can’t be muted.');
  await access(MEDIAMTX);
  const reserved = createServer().listen(0, '127.0.0.1');
  await once(reserved, 'listening');
  const { port } = reserved.address() as { port: number };
  await new Promise((done) => { reserved.close(done); });
  fakes.push(spawn('python3', ['-I', join(root, 'web/tests/e2e/soundcam.py'), String(port), MEDIAMTX, 'aac'], { stdio: 'inherit' }));
  const main = `rtsp://127.0.0.1:${port}/aac`;
  directory = await mkdtemp(join(tmpdir(), 'sw-talk-'));
  log = join(directory, 'talk');
  [fixture] = await Promise.all([RecorderFixture.start(0, 'mixed', false, false, false, { serverEnv: { SW_TEST_SPEAKERS: '1' } }),
    until(async () => (await published(main)) || undefined)]);
  camera = await addFakeCamera(fixture, fakes, 'Gate', undefined, ['--speaker', 'alaw', '--talk-log', log], main);
  sam = randomUUID();
  await fixture.user(sam, { name: 'Sam', role: 'viewer', grants: [{ camera_id: camera, live: true, playback: true, sound: true, talk: true }] });
  // It isn't recorded, so nothing has asked it yet.
  await until(async () => (await fixture.api<SpeakerHealth>('POST', `/cameras/${camera}/speaker/check`).catch(() => null))?.value.state === 'yes' || undefined, 20_000,
    'The camera was never found to have a speaker.');
});

test.afterAll(async () => {
  for (const context of contexts) await context.close();
  await fixture?.close();
  for (const fake of fakes) {
    if (fake.exitCode !== null) continue;
    fake.kill('SIGTERM');
    await once(fake, 'exit');
  }
  if (directory) await rm(directory, { recursive: true });
});

test('held, the voice reaches the camera and everybody else sees who talks; let go, it is over', async ({ browser }) => {
  const [talker, watcher, grid] = [await person(browser, sam), await person(browser), await person(browser)];
  await Promise.all([talker.goto(`${fixture.origin}/camera/${camera}`), watcher.goto(`${fixture.origin}/camera/${camera}`), grid.goto(fixture.origin)]);
  for (const page of [talker, watcher]) await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-live', 'true', { timeout: 15_000 });
  await expect(button(talker)).toHaveAttribute('aria-pressed', 'false');
  const sound = talker.locator('[data-sound-button]');
  await expect(sound).toHaveAttribute('aria-pressed', 'false');
  await shot(talker, 'desktop-shut');
  await button(talker).click();
  await expect(hold(talker)).toContainText('Hold to Talk');
  await shot(talker, 'desktop-open');
  // The camera's sound comes on with the bar.
  await expect(sound).toHaveAttribute('aria-pressed', 'true');
  await expect.poll(() => heard(talker)).toBeCloseTo(1, 2);
  // The microphone is off until it is held.
  expect(await microphones(talker)).toEqual({ opened: 0, live: 0 });

  // A tap says nothing to anybody, but how it works.
  await hold(talker).click({ delay: 40 });
  await expect(talker.locator('[data-talk-under]')).toHaveText('Hold the button for as long as you talk');

  await hold(talker).hover();
  await talker.mouse.down();
  await expect(bar(talker)).toHaveAttribute('data-talk-bar', 'talking');
  await expect(hold(talker)).toContainText('Talking');
  expect((await microphones(talker)).live).toBe(1);
  await expect(watcher.locator('[data-talk-pill]')).toHaveText('Sam is talking');
  await expect(grid.locator(`[data-camera="${camera}"] [data-tile-talk]`)).toHaveText('Sam is talking');
  // Muted for Sam alone while that goes on.
  expect(await heard(talker)).toBeCloseTo(0, 2);
  await expect(sound).toHaveAttribute('title', 'Muted while you talk');
  // Not to Sam, who knows.
  await expect(talker.locator('[data-talk-pill]')).toHaveCount(0);
  await shot(watcher, 'desktop-else');
  await shot(grid, 'desktop-grid-else');
  await button(watcher).click();
  await expect(hold(watcher)).toHaveAttribute('aria-disabled', 'true');
  await shot(watcher, 'desktop-else-open');
  await expect(talker.locator('[data-talk-time]')).toHaveText('0:02');
  await shot(talker, 'desktop-talking');
  // Let go anywhere.
  await talker.mouse.move(20, 300);
  await talker.mouse.up();
  await expect(bar(talker)).toHaveAttribute('data-talk-bar', 'idle');
  expect((await microphones(talker)).live).toBe(0);
  await expect(grid.locator('[data-tile-talk]')).toHaveCount(0);
  await expect(hold(watcher)).toContainText('Hold to Talk');
  await expect.poll(() => heard(talker)).toBeCloseTo(1, 2);
  await expect(sound).toHaveAttribute('aria-pressed', 'true');

  // By its key, and leaving the window ends it, for good.
  await talker.keyboard.down('h');
  await expect(talker.locator('[data-talk-time]')).toHaveText('0:01');
  await talker.evaluate(() => window.dispatchEvent(new Event('blur')));
  await expect(talker.locator('[data-talk-under]')).toHaveText('Talking stopped when you left');
  expect((await microphones(talker)).live).toBe(0);
  await talker.keyboard.up('h');
  await button(talker).click();
  // The sound was off before, and is again.
  await expect(bar(talker)).toHaveCount(0);
  await expect(sound).toHaveAttribute('aria-pressed', 'false');
  expect(await heard(talker)).toBeNull();

  // What the camera's speaker got: the note, for as long as each was held.
  await expect.poll(async () => (await spoken()).map((samples) => seconds(samples, NOTE)).filter((each) => each > 0.5).length).toBe(2);
  expect(Math.max(...(await spoken()).map((samples) => seconds(samples, NOTE)))).toBeGreaterThan(1.8);
  const { value } = await fixture.api<{ items: Talk[] }>('GET', `/cameras/${camera}/talks`);
  expect(value.items.filter(({ duration_us }) => (duration_us ?? 0) > 1_800_000).map(({ by_name }) => by_name)).toEqual(['Sam']);

  if (!shots) return;
  const phone = await person(browser, undefined, true), other = await person(browser, sam, true);
  await phone.goto(`${fixture.origin}/camera/${camera}`);
  await other.goto(`${fixture.origin}/camera/${camera}`);
  for (const page of [phone, other]) await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-live', 'true', { timeout: 15_000 });
  await button(phone).tap();
  await expect(hold(phone)).toBeVisible();
  await shot(phone, 'phone-open');
  await hold(phone).press('Enter');
  await expect(phone.locator('[data-talk-time]')).toHaveText('0:01');
  await shot(phone, 'phone-talking');
  await expect(other.locator('[data-talk-pill]')).toBeVisible();
  await shot(other, 'phone-else');
  await hold(phone).press('Enter');
  // A camera's own volume is read at its main stream's address, so this one has both streams itself.
  const porch = await addFakeCamera(fixture, fakes, 'Porch', undefined, ['--speaker', 'aac', '--speaker-volume']);
  await until(async () => (await fixture.api<SpeakerHealth>('POST', `/cameras/${porch}/speaker/check`).catch(() => null))?.value.state === 'yes' || undefined, 20_000);
  for (const [page, name] of [[watcher, 'desktop'], [phone, 'phone']] as const) {
    await page.goto(`${fixture.origin}/settings/cameras/${porch}`);
    const row = page.locator('[data-settings-row="camera-speaker"]');
    await row.evaluate((element) => element.scrollIntoView({ block: 'center' }));
    await expect(page.locator('[data-settings-row="camera-sound-speaker"]')).toBeVisible();
    await row.evaluate((element) => element.scrollIntoView({ block: 'center' }));
    await shot(page, `${name}-settings`);
    await page.goto(`${fixture.origin}/settings/cameras/${camera}`);
    await page.locator('button[data-camera-talks]').click();
    await expect(page.locator('[data-settings-dialog="talks"]')).toBeVisible();
    await shot(page, `${name}-settings-log`);
    await page.goto(`${fixture.origin}/settings/people/${sam}`);
    await expect(page.locator('[data-grant="talk"]').first()).toBeVisible();
    await page.locator('[data-grants]').evaluate((element) => element.scrollIntoView({ block: 'center' }));
    await shot(page, `${name}-people`);
  }
});
