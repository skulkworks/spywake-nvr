import { spawn, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { access, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { join } from 'node:path';
import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import type { Camera } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import type { SoundProbe } from '../../src/lib/sw/sound-worklet';
import { published, RecorderFixture, root, until, useLoopbackApp } from './fixture';

// Hearing a camera live in Chrome, against the fixture server and a pretend camera whose
// picture flashes white as a tone begins (`soundcam.py`). The browser is muted (playwright.config.ts): what is heard is read in
// the audio worklet, and when, from the browser's own account of its output. The camera is a drawing, so its pixels may
// be read here. With SW_SOUND_OUT set, the numbers go there as JSON; SW_SOUND_BOXES=1 has the picture held for boxes.
//
// Needs ffmpeg and .tools/mediamtx-v1.22.1 (`python3 tools/camsim/camsim.py` fetches it).

const MEDIAMTX = join(root, '.tools/mediamtx-v1.22.1');
const KINDS = ['aac', 'ulaw', 'opus', 'silent'] as const;
type Watching = { flashes: number[]; stats(): LiveStats | null; probe(): Promise<{ probe: SoundProbe; heardAtMs: number[] } | null> };
type TestWindow = Window & {
  swCameraPicture?: () => { stats: LiveStats | null };
  swHearing?: { context: AudioContext; node: AudioWorkletNode };
  watching: Watching;
};

let fixture: RecorderFixture;
let camera: ChildProcess;
let context: BrowserContext;
const ids: Record<string, string> = {};

test.beforeAll(async ({ browser, browserName }) => {
  test.skip(browserName !== 'chromium', 'WebKit under Playwright can’t be muted, and gives no sound for 8 kHz.');
  await access(MEDIAMTX);
  const reserved = createServer().listen(0, '127.0.0.1');
  await once(reserved, 'listening');
  const { port } = reserved.address() as { port: number };
  await new Promise((done) => { reserved.close(done); });
  camera = spawn('python3', ['-I', join(root, 'web/tests/e2e/soundcam.py'), String(port), MEDIAMTX, ...KINDS], { stdio: 'inherit' });
  await until(async () => (await Promise.all(KINDS.map((kind) => published(`rtsp://127.0.0.1:${port}/${kind}`)))).every(Boolean) || undefined);
  fixture = await RecorderFixture.start(0, 'mixed', false, false, false, { analysis: process.env.SW_SOUND_BOXES === '1' });
  for (const kind of KINDS) {
    const url = `rtsp://127.0.0.1:${port}/${kind}`;
    const made = await fixture.addCamera(kind, { main: url, sub: url }, 'continuous');
    ids[kind] = made.id;
  }
  context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 720 } });
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([await fixture.sessionCookie()]);
});

test.afterAll(async () => {
  await context?.close();
  await fixture?.close();
  if (camera && camera.exitCode === null) {
    camera.kill('SIGTERM');
    await once(camera, 'exit');
  }
});

async function sound(name: string, mode: 'off' | 'live') {
  const { config, id } = fixture.cameras.find((each) => each.name === name)!;
  const { etag } = await fixture.api('GET', `/cameras/${id}`);
  await fixture.api('PUT', `/cameras/${id}`, { ...config, sound: mode }, { 'If-Match': etag! });
}

async function open(page: Page, kind: string) {
  await page.goto(`${fixture.origin}/camera/${ids[kind]}`);
  await expect.poll(() => page.evaluate(() => (window as unknown as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 10_000 }).toBeGreaterThan(5);
}

/** Notes when the picture on the page turns white, by the page's frames, and reads the worklet. */
async function watch(page: Page) {
  await page.evaluate(() => {
    const page = window as unknown as TestWindow;
    const small = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true })!;
    const flashes: number[] = [];
    let white = true;
    const look = (now: number) => {
      requestAnimationFrame(look);
      const canvas = document.querySelector<HTMLCanvasElement>('[data-camera-screen] canvas.shown');
      if (!canvas) return;
      small.drawImage(canvas, 0, 0, 1, 1);
      const bright = small.getImageData(0, 0, 1, 1).data[1] > 128;
      if (bright && !white) flashes.push(now);
      white = bright;
    };
    requestAnimationFrame(look);
    page.watching = {
      flashes, stats: () => page.swCameraPicture?.().stats ?? null,
      probe: async () => {
        const { swHearing } = page;
        if (!swHearing) return null;
        const { context, node } = swHearing;
        const probe = await new Promise<SoundProbe>((done) => {
          node.port.onmessage = ({ data }: MessageEvent<SoundProbe>) => done(data);
          node.port.postMessage({ type: 'probe' });
        });
        const at = context.getOutputTimestamp();
        return { probe, heardAtMs: probe.onsets.map((s) => at.performanceTime! + (s - at.contextTime!) * 1000) };
      },
    };
  });
}

const spread = (values: number[]) => {
  const sorted = [...values].sort((a, b) => a - b), at = (p: number) => Math.round((sorted[Math.floor((sorted.length - 1) * p)] ?? NaN) * 10) / 10;
  return { n: sorted.length, min: at(0), median: at(0.5), p95: at(0.95), max: at(1) };
};

/** The picture over `seconds`: how late in each second it flashes, and what the view counted. */
async function picture(page: Page, seconds: number) {
  const before = await page.evaluate(() => { const { watching } = window as unknown as TestWindow; watching.flashes.length = 0; return watching.stats()!; });
  await page.waitForTimeout(seconds * 1000);
  const { flashes, after, origin } = await page.evaluate(() => {
    const { watching } = window as unknown as TestWindow;
    return { flashes: [...watching.flashes], after: watching.stats()!, origin: performance.timeOrigin };
  });
  const gaps = flashes.slice(1).map((at, i) => at - flashes[i]);
  return { flashes, phase: flashes.map((at) => (origin + at) % 1000), between: spread(gaps), drawn: after.drawn - before.drawn, late: after.late - before.late, dropped: after.dropped - before.dropped,
    playoutDelayMs: after.playoutDelayUs / 1000 };
}

const speaker = (page: Page) => page.getByRole('button', { name: 'Sound', exact: true });

test('a camera with a microphone has a speaker without anybody turning it on, one without has none, and it opens silent every time', async () => {
  const page = await context.newPage();
  await open(page, 'silent');
  await expect(page.locator('[data-sound-button], [data-sound-room]')).toHaveCount(0);
  await open(page, 'aac');
  await expect(speaker(page)).toHaveAttribute('aria-pressed', 'false');
  // Nothing is made for the sound before it is asked for.
  expect(await page.evaluate(() => (window as unknown as TestWindow).swHearing === undefined)).toBe(true);
  await page.keyboard.press('m');
  await expect(speaker(page)).toHaveAttribute('aria-pressed', 'true');
  // How loud it is stands behind the arrow beside it, and the sound goes on while that is open.
  await page.getByRole('button', { name: 'Sound levels' }).click();
  await expect(page.locator('[data-sound-menu]').getByRole('slider', { name: 'Volume', exact: true })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('[data-sound-menu]')).toHaveCount(0);
  await page.keyboard.press('m');
  await expect(speaker(page)).toHaveAttribute('aria-pressed', 'false');
  await page.keyboard.press('m');
  await expect(speaker(page)).toHaveAttribute('aria-pressed', 'true');
  await page.reload();
  await expect(speaker(page)).toHaveAttribute('aria-pressed', 'false');
  await page.close();
});

test('an admin turns the sound on and off on the camera’s page, what else is saved there leaves it, and an open camera follows', async () => {
  test.setTimeout(60_000);
  const kept = async () => (await fixture.api<{ value: Camera }>('GET', `/cameras/${ids.aac}`)).value.value;
  const [camera, settings] = [await context.newPage(), await context.newPage()];
  settings.setDefaultTimeout(8_000);
  await open(camera, 'aac');
  await expect(speaker(camera)).toBeVisible();
  // A camera without a microphone says so, with nothing to choose.
  await settings.goto(`${fixture.origin}/settings/cameras/${ids.silent}`);
  const row = settings.locator('[data-settings-row="camera-sound"]');
  await expect(row).toContainText('This camera has no microphone');
  await expect(row.getByRole('radio')).toHaveCount(0);
  await expect(settings.locator('[data-sound-warning]')).toHaveCount(0);
  await settings.goto(`${fixture.origin}/settings/cameras/${ids.aac}`);
  const choice = settings.locator('[data-camera-sound]');
  // A camera added now records its sound too.
  await expect(choice).toHaveAttribute('data-camera-sound', 'recorded');
  await expect(settings.locator('[data-sound-warning]')).toBeVisible();
  await choice.getByRole('radio', { name: 'Off' }).click();
  await expect.poll(async () => (await kept()).sound).toBe('off');
  await expect(choice).toHaveAttribute('data-camera-sound', 'off');
  await expect(camera.locator('[data-sound-button], [data-sound-room]')).toHaveCount(0, { timeout: 10_000 });
  await choice.getByRole('radio', { name: 'Live only' }).click();
  await expect.poll(async () => (await kept()).sound).toBe('live');
  await expect(choice).toHaveAttribute('data-camera-sound', 'live');
  // The camera that was open all the while has its speaker now, silent until it is pressed.
  await expect(speaker(camera)).toHaveAttribute('aria-pressed', 'false', { timeout: 10_000 });
  await camera.bringToFront();
  await camera.keyboard.press('m');
  const onsets = () => camera.evaluate(async () => {
    const node = (window as unknown as TestWindow).swHearing?.node;
    if (!node) return -1;
    return (await new Promise<SoundProbe>((done) => {
      node.port.onmessage = ({ data }: MessageEvent<SoundProbe>) => done(data);
      node.port.postMessage({ type: 'probe' });
    })).onsets.length;
  });
  await expect.poll(onsets, { timeout: 15_000 }).toBeGreaterThan(2);

  // A name, how it records and an address, each saved by its own part of the page.
  await settings.bringToFront();
  await settings.locator('[data-camera-rename]').click();
  await settings.locator('[data-rename-name]').fill('Gate');
  await settings.locator('[data-rename-save]').click();
  await expect.poll(async () => (await kept()).name).toBe('Gate');
  expect((await kept()).sound).toBe('live');
  const record = settings.locator('[data-popup="record"]');
  await record.locator('[data-popup-button]').click();
  await record.locator('[data-popup-list] [data-value="sub-only"]').click();
  await settings.locator('[data-settings-dialog="ask-first"] [data-confirm]').click();
  await expect.poll(async () => (await kept()).settings.main.find((each) => each.key === 'mode')?.value).toBe('off');
  expect((await kept()).sound).toBe('live');
  const other = fixture.cameras.find((each) => each.name === 'ulaw')!.config.endpoints.sub!;
  await settings.locator('[data-connection-edit]').click();
  await settings.locator('[data-connection-sub]').fill(other);
  await settings.locator('[data-connection-save]').click();
  await expect.poll(async () => (await kept()).endpoints.sub).toBe(other);
  expect((await kept()).sound).toBe('live');

  await choice.getByRole('radio', { name: 'Off' }).click();
  await expect.poll(async () => (await kept()).sound).toBe('off');
  await expect(choice).toHaveAttribute('data-camera-sound', 'off');
  await expect(camera.locator('[data-sound-button]')).toHaveCount(0, { timeout: 10_000 });
  await expect.poll(() => camera.evaluate(() => (window as unknown as TestWindow).swHearing === undefined)).toBe(true);
  await Promise.all([camera.close(), settings.close()]);
  await sound('aac', 'live');
});

for (const kind of ['aac', 'ulaw', 'opus'] as const) {
  test(`${kind}: a recording is heard with its picture, silent while paused, and saved with its sound`, async () => {
    test.setTimeout(90_000);
    const page = await context.newPage();
    await open(page, kind);
    const began = fixture.cameras.find((each) => each.name === kind)!.id;
    const ranges = async () => {
      const nowUs = Date.now() * 1000;
      return (await fixture.api<{ ranges: { start_us: number; end_us: number }[] }>('GET', `/cameras/${began}/sound/coverage?stream=main&start_us=${nowUs - 600_000_000}&end_us=${nowUs}`)).value.ranges;
    };
    await expect.poll(async () => { const last = (await ranges()).at(-1); return last ? (last.end_us - last.start_us) / 1e6 : 0; }, { timeout: 45_000 }).toBeGreaterThan(24);
    await watch(page);
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowLeft');
    await expect(page.getByText('Recorded', { exact: false }).first()).toBeVisible();
    await expect(speaker(page)).toHaveAttribute('aria-pressed', 'false');
    await page.keyboard.press('m');
    await expect(speaker(page)).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.press('Space');
    await page.waitForTimeout(8_000);
    const { flashes, heard } = await page.evaluate(async () => {
      const { watching } = window as unknown as TestWindow;
      return { flashes: [...watching.flashes], heard: (await watching.probe())! };
    });
    const offsets = heard.heardAtMs.filter((at) => at > flashes[0] - 500 && at < flashes.at(-1)! + 500)
      .map((at) => at - flashes.reduce((a, b) => (Math.abs(b - at) < Math.abs(a - at) ? b : a)));
    console.log(kind, 'recorded', JSON.stringify({ soundAfterPictureMs: spread(offsets), jumps: heard.probe.jumps }));
    expect(offsets.length).toBeGreaterThan(3);
    expect(Math.abs(spread(offsets).median)).toBeLessThan(150);
    // Paused, no further tone begins.
    await page.keyboard.press('Space');
    await page.waitForTimeout(500);
    const count = () => page.evaluate(async () => (await (window as unknown as TestWindow).watching.probe())!.probe.onsets.at(-1));
    const last = await count();
    await page.waitForTimeout(2_500);
    expect(await count()).toBe(last);

    const range = (await ranges()).at(-1)!;
    const answer = await context.request.get(`${fixture.origin}/v0/cameras/${began}/export?stream=main&start_us=${range.start_us + 3_000_000}&end_us=${range.start_us + 11_000_000}&sound=1`);
    expect(answer.status()).toBe(200);
    expect(answer.headers()['x-sound']).toBe('included');
    const body = await answer.body();
    expect(body.length).toBe(Number(answer.headers()['content-length']));
    if (process.env.SW_SOUND_OUT) await writeFile(`${process.env.SW_SOUND_OUT}.${kind}.mp4`, body);
    await page.close();
  });
}

const results: Record<string, unknown> = {};
const seconds = Number(process.env.SW_SOUND_SECONDS ?? 10);
for (const kind of ['ulaw', 'aac', 'opus'] as const) {
  test(`${kind}: the sound goes with the picture, and the picture is as it was without it`, async () => {
    test.setTimeout(40_000 + seconds * 2_000);
    const page = await context.newPage();
    await open(page, kind);
    await watch(page);
    await page.waitForTimeout(3_000);
    const off = await picture(page, seconds);
    // By its key: the buttons over the picture have faded by now.
    await page.keyboard.press('m');
    await page.waitForTimeout(3_000);
    const on = await picture(page, seconds);
    const heard = (await page.evaluate(() => (window as unknown as TestWindow).watching.probe()))!;
    const offsets = heard.heardAtMs.filter((at) => at > on.flashes[0] - 500 && at < on.flashes.at(-1)! + 500)
      .map((at) => at - on.flashes.reduce((a, b) => (Math.abs(b - at) < Math.abs(a - at) ? b : a)));
    const summary = {
      picture: { off: { ...off, flashes: undefined, phase: spread(off.phase) }, on: { ...on, flashes: undefined, phase: spread(on.phase) } },
      laterWithSoundMs: spread(on.phase).median - spread(off.phase).median, soundAfterPictureMs: spread(offsets),
      jumps: heard.probe.jumps, behindPictureMs: heard.probe.behindUs / 1000,
    };
    results[kind] = summary;
    console.log(kind, JSON.stringify(summary));
    if (process.env.SW_SOUND_OUT) await writeFile(process.env.SW_SOUND_OUT, JSON.stringify(results, null, 1));
    expect(offsets.length).toBeGreaterThan(seconds / 2);
    // The sound is no earlier than people notice (45 ms) and, on this machine, never far behind; the picture hasn't moved.
    expect(summary.soundAfterPictureMs.median).toBeGreaterThan(-45);
    expect(summary.soundAfterPictureMs.median).toBeLessThan(250);
    expect(Math.abs(summary.laterWithSoundMs)).toBeLessThan(35);
    expect(on.dropped).toBe(0);
    await page.close();
  });
}
