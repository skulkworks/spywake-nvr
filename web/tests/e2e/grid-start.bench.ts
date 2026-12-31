// How soon a grid of nine shows live pictures over a slow line, with one live connection and with several:
//   SW_FIXTURE_CLIPS=<clips> npx playwright test -c playwright.benchmark.config.ts --project chrome grid-start
// `grid-start-clips.sh <clips>` makes them. With `-g steady` it watches the first minute instead: whether every tile is in
// 4K and stays so, how long any stands still, and how wrong the clock is. With `-g carries` it watches what the grid does on
// lines that carry its main streams, or don't: these run through a Linux container (`far-line/`, needs docker with a VM that reaches
// this Mac at 192.168.64.1), where this Mac's own TCP meets the delay, the rate and the losses. SW_BENCH_CASES picks some by name,
// and `grid-start-clips.sh <clips> 8.9` makes nine cameras send 80 Mb/s. SW_BENCH_CONNECTIONS: the settings compared, "1,rule" unless given; SW_BENCH_RUNS: 3.
import { execFile, spawn } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import { connect, createServer, type Socket } from 'node:net';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { chromium, expect, test, type Page } from '@playwright/test';
import { RecorderFixture, root } from './fixture';

const CAMERAS = 9;
const WAY_MS = Number(process.env.SW_BENCH_WAY_MS ?? 70);
const MBPS = Number(process.env.SW_BENCH_MBPS ?? 50);
const BYTES_PER_MS = MBPS * 1_000_000 / 8 / 1000;
const AHEAD = 4_000_000;
const RUNS = Number(process.env.SW_BENCH_RUNS ?? 3);
const SETTINGS = (process.env.SW_BENCH_CONNECTIONS ?? '1,rule').split(',');

/** Runs what it is given at the time given with it, and never before what it was given earlier: timers alone don't keep that. */
function inOrder() {
  const waiting: { at: number; run: () => void }[] = [];
  let timer: ReturnType<typeof setTimeout> | undefined;
  const go = () => {
    timer = undefined;
    while (waiting.length && waiting[0].at <= performance.now()) waiting.shift()!.run();
    if (waiting.length) timer = setTimeout(go, Math.max(0, waiting[0].at - performance.now()));
  };
  return (at: number, run: () => void) => {
    waiting.push({ at, run });
    timer ??= setTimeout(go, Math.max(0, at - performance.now()));
  };
}

/**
 * A line to `port`: 70 ms each way (SW_BENCH_WAY_MS), 50 Mb/s (SW_BENCH_MBPS) down for all its connections together, a round trip to connect, and TCP's slow
 * start (ten packets, doubling each round trip) on each connection. Nothing is lost on it. A connection takes 4 MB from the
 * server ahead of what it has sent, as a socket does, and then makes it wait.
 */
async function line(port: number) {
  let free = 0;
  const sockets = new Set<Socket>();
  const server = createServer({ allowHalfOpen: true }, (near) => {
    const far = connect({ port, host: '127.0.0.1', allowHalfOpen: true });
    const opened = performance.now();
    let window = 14_600, flying = 0, waiting: Buffer[] = [], held = 0, ended = false;
    for (const socket of [near, far]) {
      sockets.add(socket);
      socket.setNoDelay(true);
      socket.on('error', () => { near.destroy(); far.destroy(); });
      socket.on('close', () => { sockets.delete(socket); near.destroy(); if (socket === near) far.destroy(); });
    }
    const up = inOrder(), down = inOrder();
    near.on('data', (data) => up(Math.max(performance.now() + WAY_MS, opened + 3 * WAY_MS), () => far.write(data)));
    near.on('end', () => up(0, () => far.end()));
    const pump = () => {
      while (waiting.length && flying < window) {
        const room = Math.min(window - flying, 14_600);
        const part = waiting[0].subarray(0, room);
        if (part.length === waiting[0].length) waiting.shift();
        else waiting[0] = waiting[0].subarray(room);
        flying += part.length;
        held -= part.length;
        free = Math.max(free, performance.now()) + part.length / BYTES_PER_MS;
        down(free + WAY_MS, () => {
          near.write(part);
          setTimeout(() => { flying -= part.length; window = Math.min(4_000_000, window + part.length); pump(); }, WAY_MS);
        });
      }
      if (held < AHEAD) far.resume();
      if (!waiting.length && ended) { ended = false; down(0, () => near.end()); }
    };
    far.on('data', (data) => {
      waiting.push(data);
      held += data.length;
      if (held >= AHEAD) far.pause();
      pump();
    });
    far.on('end', () => { ended = true; pump(); });
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  return { port: (server.address() as { port: number }).port, close: () => { for (const socket of sockets) socket.destroy(); server.close(); } };
}

type Tile = { startedAt: number | null; stats: { sampledAtMs: number; lastDrawnAtMs: number; dropped: number; excluded: number; decoderErrors: number; stepDowns: number; firstMs: number | null; drawn: number; scoredDrawn: number; connection: number | null; profile: string; codec: string | null } | null };
type Row = { connections: string; how: string; run: number; first: number; last: number; all: number[]; used: number; opened: number[] };
/** A grid left playing while its cameras go over to their connections: the longest any tile stood still, and what its decoders say. */
type Playing = { connections: string; how: string; run: number; used: number; longestMs: number; dropped: number; excluded: number; errors: number; stepDowns: number };

/** Seconds from `since` (the page's clock) to each tile's first live picture. */
async function pictures(page: Page, since: number) {
  const read = () => page.evaluate(() => Object.values((window as unknown as { swGridPictures?: () => { cameras: Record<string, Tile> } }).swGridPictures?.().cameras ?? {}));
  await expect.poll(async () => (await read()).filter(({ stats }) => (stats?.scoredDrawn ?? 0) > 0).length, { timeout: 40_000, intervals: [100] }).toBe(CAMERAS);
  const tiles = await read();
  for (const { stats } of tiles) expect(stats).toMatchObject({ profile: 'main', codec: 'hevc' });
  return { at: tiles.map(({ startedAt, stats }) => Math.round(startedAt! + stats!.firstMs! - since) / 1000).sort((a, b) => a - b),
    used: new Set(tiles.map(({ stats }) => stats!.connection)).size };
}

/** Chrome, whose connections to the server go down the line at port `far`. */
async function launch(fixture: RecorderFixture, far: number) {
  const { port, hostname, host } = new URL(fixture.origin);
  // Its certificate is trusted by its key, so files are kept between loads as from a server with a real one.
  const { stdout: pin } = await promisify(execFile)('sh', ['-c',
    `openssl s_client -connect ${host} </dev/null 2>/dev/null | openssl x509 -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64`]);
  return chromium.launch({ channel: 'chrome', args: ['--disable-quic', '--mute-audio',
    // The page keeps the server's own address, which the server checks, and its connections go down the line.
    `--host-resolver-rules=MAP ${hostname}:${port} 127.0.0.1:${far}`, `--ignore-certificate-errors-spki-list=${pin.trim()}`] });
}

test('a grid of nine over a line of 140 ms', async () => {
  test.setTimeout(1_200_000);
  const fixture = await RecorderFixture.start(CAMERAS, 'all-hevc', false, false, false, { timedStills: false });
  const far = await line(Number(new URL(fixture.origin).port));
  const { origin } = fixture;
  const browser = await launch(fixture, far.port);
  const rows: (Row | Playing)[] = [];
  const say = (row: Row | Playing) => { rows.push(row); console.log(JSON.stringify(row)); };
  async function visitor(connections: string, run: number) {
    const context = await browser.newContext({ viewport: { width: 1600, height: 900 }, deviceScaleFactor: 2 });
    await context.addCookies([await fixture.sessionCookie()]);
    if (connections !== 'rule') await context.addInitScript((value) => localStorage.setItem('sw.live.connections', value), connections);
    const page = await context.newPage();
    let opened: number[] = [], from = 0;
    page.on('websocket', (socket) => { if (socket.url().includes('purpose=live')) opened.push(Math.round(Date.now() - from) / 1000); });
    const measure = async (how: string, act: () => Promise<number>) => {
      opened = [];
      from = Date.now();
      const { at, used } = await pictures(page, await act());
      say({ connections, how, run, first: at[0], last: at[CAMERAS - 1], all: at, used, opened: [...opened] });
    };
    const back = () => page.evaluate(() => {
      const now = performance.now();
      [...document.querySelectorAll('a')].find((link) => link.textContent?.trim() === 'Cameras')!.click();
      return now;
    });
    return {
      /** After the start itself, whose pictures from the last key on come all at once. */
      async playing(ms: number) {
        await page.waitForTimeout(1_300);
        const read = await page.evaluate(async (ms) => {
          const hook = (window as unknown as { swGridPictures: () => { cameras: Record<string, Tile> } }).swGridPictures;
          const all = () => Object.values(hook().cameras).map(({ stats }) => stats!);
          const before = all(), end = performance.now() + ms;
          let longestMs = 0;
          while (performance.now() < end) {
            await new Promise((done) => setTimeout(done, 20));
            for (const stats of all()) longestMs = Math.max(longestMs, stats.sampledAtMs - stats.lastDrawnAtMs);
          }
          const after = all(), sum = (key: 'dropped' | 'excluded' | 'decoderErrors' | 'stepDowns') => after.reduce((total, stats, index) => total + stats[key] - before[index][key], 0);
          return { used: new Set(after.map(({ connection }) => connection)).size, longestMs: Math.round(longestMs), dropped: sum('dropped'), excluded: sum('excluded'), errors: sum('decoderErrors'), stepDowns: sum('stepDowns') };
        }, ms);
        say({ connections, how: `playing for ${ms / 1000} s`, run, ...read });
      },
      async start() {
        await page.goto(origin + '/');
        await pictures(page, 0);
      },
      async away(how: string, ms: number) {
        await page.getByRole('link', { name: 'Settings', exact: true }).click();
        await expect(page.locator('a.tile')).toHaveCount(0);
        await page.waitForTimeout(ms);
        await measure(how, back);
      },
      reload: () => measure('reload', async () => { await page.reload({ waitUntil: 'commit' }); return 0; }),
      close: () => context.close(),
    };
  }
  try {
    for (let run = 1; run <= RUNS; run++) for (const connections of SETTINGS) {
      const { start, away, playing, reload, close } = await visitor(connections, run);
      // The first wait also lets a server that has just started come to rest: its first pictures are late for anybody.
      await start();
      await away('back after 22 s', 22_000);
      await playing(9_000);
      await away('back from Settings', 2_000);
      await reload();
      await close();
    }
  } finally {
    await browser.close();
    far.close();
    await fixture.close();
    await mkdir(join(root, 'web/.cache'), { recursive: true });
    await writeFile(join(root, 'web/.cache/grid-start.json'), JSON.stringify({ cameras: CAMERAS, wayMs: WAY_MS, rows }, null, 2));
  }
});

/** What a tile says of itself, read ten times a second. Server and browser are on one machine, so the clock's true offset is 0. */
type Reading = { stats: { profile: string; stepDowns: number; drawn: number; sampledAtMs: number; lastDrawnAtMs: number | null; lastPtsUs: number | null; clock: { offsetUs: number } | null } | null };

test('the first minute of a grid of nine, steady', async () => {
  test.setTimeout(1_200_000);
  const fixture = await RecorderFixture.start(CAMERAS, 'all-hevc', false, false, false, { timedStills: false });
  const far = await line(Number(new URL(fixture.origin).port));
  const browser = await launch(fixture, far.port);
  const rows: object[] = [];
  try {
    // The recorder has had time to come to rest.
    await new Promise((done) => setTimeout(done, 15_000));
    for (let run = 1; run <= RUNS; run++) for (const connections of SETTINGS) {
      const context = await browser.newContext({ viewport: { width: 1600, height: 900 }, deviceScaleFactor: 2 });
      await context.addCookies([await fixture.sessionCookie()]);
      if (connections !== 'rule') await context.addInitScript((value) => localStorage.setItem('sw.live.connections', value), connections);
      const page = await context.newPage();
      await page.goto(fixture.origin + '/');
      const seen = await page.evaluate(async (cameras) => {
        const clocks: Record<string, number | null> = {};
        let clockSince: number | null = null, longestMs = 0, longestAtS = 0, laterMs = 0, notMainAt = 0, stepDowns = 0, mains = 0, delayMs: number[] = [];
        while (performance.now() < 60_000) {
          await new Promise((done) => setTimeout(done, 100));
          const tiles = Object.values((window as unknown as { swGridPictures?: () => { cameras: Record<string, Reading> } }).swGridPictures?.().cameras ?? {}).flatMap(({ stats }) => stats ? [stats] : []);
          const now = performance.now(), offsets = tiles.flatMap(({ clock }) => clock ? [clock.offsetUs / 1000] : []);
          if (offsets.length) clockSince ??= now;
          const wrong = offsets.length ? Math.round(offsets.reduce((most, offset) => Math.abs(offset) > Math.abs(most) ? offset : most, 0)) : null;
          for (const second of [1, 5, 30]) if (clockSince !== null && now >= clockSince + second * 1000) clocks[second] ??= wrong;
          for (const { drawn, sampledAtMs, lastDrawnAtMs } of tiles) {
            const pause = drawn ? sampledAtMs - lastDrawnAtMs! : 0;
            if (pause > longestMs) { longestMs = pause; longestAtS = Math.round(now / 100) / 10; }
            if (now > 10_000) laterMs = Math.max(laterMs, pause);
          }
          const main = tiles.filter(({ profile, drawn }) => profile === 'main' && drawn);
          if (main.length < cameras) notMainAt = now;
          stepDowns = tiles.reduce((sum, tile) => sum + tile.stepDowns, 0);
          mains = main.length;
          delayMs = tiles.flatMap(({ sampledAtMs, lastPtsUs }) => lastPtsUs ? [Math.round(sampledAtMs - lastPtsUs / 1000)] : []).sort((a, b) => a - b);
        }
        return { stepDowns, longestMs: Math.round(longestMs), longestAtS, longestAfter10sMs: Math.round(laterMs), allIn4kFromS: mains === cameras ? Math.round(notMainAt / 100) / 10 : null, in4kAtTheEnd: mains, clockWrongMs: clocks, delayAtTheEndMs: delayMs };
      }, CAMERAS);
      const row = { connections, run, mbps: MBPS, ...seen };
      rows.push(row);
      console.log(JSON.stringify(row));
      await context.close();
    }
  } finally {
    await browser.close();
    far.close();
    await fixture.close();
    await mkdir(join(root, 'web/.cache'), { recursive: true });
    await writeFile(join(root, 'web/.cache/grid-steady.json'), JSON.stringify({ cameras: CAMERAS, wayMs: WAY_MS, mbps: MBPS, rows }, null, 2));
  }
});

/** This Mac, as the containers of its Linux VM reach it. Nothing else does. */
const VM_HOST = '192.168.64.1';

/** A line through a container to `port`, 70 ms each way, and `set`: how fast it is from now on, and what it loses. */
async function farLine(port: number, mbps: number, loss: number) {
  const run = promisify(execFile), name = `sw-far-line-${process.pid}`;
  await run('docker', ['build', '-q', '-t', 'sw-far-line', join(root, 'web/tests/e2e/far-line')]);
  const container = spawn('docker', ['run', '--rm', '--name', name, '--cap-add', 'NET_ADMIN', '-p', '127.0.0.1::9000', 'sw-far-line', VM_HOST, String(port)], { stdio: ['ignore', 'pipe', 'inherit'] });
  await new Promise<void>((ready, failed) => { container.stdout.once('data', () => ready()); container.once('exit', () => failed(new Error('The line did not start.'))); });
  const { stdout } = await run('docker', ['port', name, '9000']);
  // The queue holds what is on its way, and 150 ms more.
  const set = (mbps: number, loss: number) => run('docker', ['exec', name, 'tc', 'qdisc', 'change', 'dev', 'ifb0', 'root', 'netem', 'delay', '70ms',
    ...(loss ? ['loss', `${loss}%`] : ['loss', '0%']), 'rate', `${Math.round(mbps * 1000)}kbit`, 'limit', String(Math.max(100, Math.round(mbps * 1e6 / 8 * 0.22 / 1500)))]);
  await set(mbps, loss);
  return { port: Number(stdout.trim().split(':').at(-1)), set,
    async state() { return (await run('docker', ['exec', name, 'tc', '-s', 'qdisc', 'show', 'dev', 'ifb0'])).stdout; },
    async close() { await run('docker', ['rm', '-f', name]).catch(() => {}); } };
}

/** What the grid needs with its headers, in Mb/s. */
const NEED = Number(process.env.SW_BENCH_NEED ?? 84);
type Step = { at: number; times: number; loss?: number };
/** What the person does: open the first camera, go back to the grid, or load the page again. */
type Act = { at: number; act: 'open' | 'back' | 'reload' };
const CASES: Record<string, { seconds: number; steps: Step[]; acts?: Act[] }> = {
  'plenty, 0.2% lost': { seconds: 60, steps: [{ at: 0, times: 3.5, loss: 0.2 }] },
  // These two with the owner's bit rate: `grid-start-clips.sh <clips>`, SW_BENCH_NEED=11.5.
  'plenty, 0.2% lost, with a camera opened': { seconds: 120, steps: [{ at: 0, times: 3.5, loss: 0.2 }], acts: [{ at: 50, act: 'open' }, { at: 62, act: 'back' }] },
  '0.4 for 20 s, with a camera opened': { seconds: 130,
    steps: [{ at: 0, times: 3.5, loss: 0.2 }, { at: 25, times: 0.4, loss: 0.2 }, { at: 45, times: 3.5, loss: 0.2 }],
    acts: [{ at: 52, act: 'open' }, { at: 58, act: 'back' }] },
  '0.4 for 20 s, with a reload on small streams': { seconds: 85,
    steps: [{ at: 0, times: 3.5, loss: 0.2 }, { at: 25, times: 0.4, loss: 0.2 }, { at: 45, times: 3.5, loss: 0.2 }], acts: [{ at: 50, act: 'reload' }] },
  'plenty': { seconds: 45, steps: [{ at: 0, times: 3.5 }] },
  '1.3 times the need': { seconds: 60, steps: [{ at: 0, times: 1.3 }] },
  '0.6 times the need': { seconds: 60, steps: [{ at: 0, times: 0.6 }] },
  '0.4 for 20 s': { seconds: 130, steps: [{ at: 0, times: 1.3 }, { at: 25, times: 0.4 }, { at: 45, times: 1.3 }] },
  'a stall of 3 s': { seconds: 60, steps: [{ at: 0, times: 1.3 }, { at: 25, times: 1.3, loss: 100 }, { at: 28, times: 1.3 }] },
};
type Second = { s: number; main: number; line: number; decoder: number; drawn: number; dropped: number; behindMs: number; worstMs: number;
  /** Of each tile: its connection, whether it is on main, and the pictures that came in this second. */
  tiles: [connection: number | null, main: boolean, came: number][] };

test('what the grid does on a line that carries it, or not', async () => {
  test.setTimeout(1_800_000);
  const fixture = await RecorderFixture.start(CAMERAS, 'all-hevc', false, false, false, { timedStills: false, address: VM_HOST });
  const far = await farLine(Number(new URL(fixture.origin).port), 1000, 0);
  const browser = await launch(fixture, far.port);
  const rows: object[] = [];
  try {
    await new Promise((done) => setTimeout(done, 15_000));
    for (const name of process.env.SW_BENCH_CASES?.split(';') ?? Object.keys(CASES)) {
      const { steps, acts = [] } = CASES[name], seconds = Number(process.env.SW_BENCH_SECONDS ?? CASES[name].seconds), timers: ReturnType<typeof setTimeout>[] = [];
      await far.set(steps[0].times * NEED, steps[0].loss ?? 0);
      const context = await browser.newContext({ viewport: { width: 1600, height: 900 }, deviceScaleFactor: 2 });
      await context.addCookies([await fixture.sessionCookie()]);
      const page = await context.newPage();
      await page.goto(fixture.origin + '/', { waitUntil: 'commit' });
      for (const { at, times, loss } of steps.slice(1)) timers.push(setTimeout(() => void far.set(times * NEED, loss ?? 0), at * 1000));
      const act = ({ act }: Act) => act === 'open' ? page.locator('a.tile').first().click() : act === 'back' ? page.goBack() : page.reload({ waitUntil: 'commit' });
      for (const step of acts) if (step.act !== 'reload') timers.push(setTimeout(() => void act(step).catch(console.error), step.at * 1000));
      const watch = (from: number, to: number) => page.evaluate(async ([from, to]) => {
        type Stats = NonNullable<Reading['stats']> & { reason: string; dropped: number; connection: number | null; received: number };
        const all = () => Object.values((window as unknown as { swGridPictures?: () => { cameras: Record<string, { stats: Stats | null }> } }).swGridPictures?.().cameras ?? {}).flatMap(({ stats }) => stats ? [stats] : []);
        const timeline: Second[] = [];
        let before = { drawn: 0, dropped: 0 }, came: number[] = [], used = 0;
        for (let s = from + 1; s <= to; s++) {
          await new Promise((done) => setTimeout(done, Math.max(0, (s - from) * 1000 - performance.now())));
          const tiles = all(), behind = tiles.map(({ lastPtsUs }) => lastPtsUs ? performance.timeOrigin + performance.now() - lastPtsUs / 1000 : Infinity).sort((a, b) => a - b);
          const sum = (key: 'drawn' | 'dropped') => tiles.reduce((total, tile) => total + tile[key], 0), now = { drawn: sum('drawn'), dropped: sum('dropped') };
          used = Math.max(used, new Set(tiles.map(({ connection }) => connection).filter(Boolean)).size);
          const of = (reason: string) => tiles.filter((tile) => tile.reason === reason).length, ms = (value = Infinity) => Number.isFinite(value) ? Math.round(value) : -1;
          timeline.push({ s, main: tiles.filter(({ profile, drawn }) => profile === 'main' && drawn).length, line: of('line'), decoder: of('decoder-pressure'),
            drawn: now.drawn - before.drawn, dropped: now.dropped - before.dropped, behindMs: ms(behind[behind.length >> 1]), worstMs: ms(behind.at(-1)),
            tiles: tiles.map(({ connection, profile, received }, index) => [connection, profile === 'main', received - (came[index] ?? 0)]) });
          before = now;
          came = tiles.map(({ received }) => received);
        }
        return { timeline, used };
      }, [from, to]);
      const reload = acts.find((step) => step.act === 'reload' && step.at < seconds), first = await watch(0, reload?.at ?? seconds);
      if (reload) await act(reload);
      const second = reload ? await watch(reload.at, seconds) : { timeline: [], used: 0 };
      const timeline = [...first.timeline, ...second.timeline], used = Math.max(first.used, second.used);
      timers.forEach(clearTimeout);
      // Only of seconds in which the grid is on the screen.
      const changes = timeline.filter(({ tiles }) => tiles.length).flatMap(({ s, line }, index, shown) => (line > 0) !== ((shown[index - 1]?.line ?? 0) > 0) ? [`${s} s: ${line ? 'small' : 'main'}`] : []);
      const later = timeline.filter(({ s }) => s > 10), most = (key: 'behindMs' | 'worstMs') => Math.max(...later.map((second) => second[key]));
      const row = { name, used, changes, decoder: Math.max(...timeline.map(({ decoder }) => decoder)), dropped: timeline.reduce((sum, { dropped }) => sum + dropped, 0),
        allMainFromS: timeline.find(({ main }) => main === CAMERAS)?.s ?? null, behindMs: { middle: later.map(({ behindMs }) => behindMs).sort((a, b) => a - b)[later.length >> 1], most: most('behindMs'), worstTile: most('worstMs'), end: timeline.at(-1)!.behindMs } };
      rows.push({ ...row, timeline, line: await far.state() });
      console.log(JSON.stringify(row));
      console.log(timeline.map(({ s, main, line, drawn, dropped, behindMs, worstMs }) => `${s}:${main}/${line} ${drawn}-${dropped} ${behindMs}/${worstMs}`).join(' | '));
      await context.close();
    }
  } finally {
    await browser.close();
    await far.close();
    await fixture.close();
    await mkdir(join(root, 'web/.cache'), { recursive: true });
    await writeFile(join(root, 'web/.cache/grid-line.json'), JSON.stringify({ cameras: CAMERAS, need: NEED, rows }, null, 2));
  }
});
