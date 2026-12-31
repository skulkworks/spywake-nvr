import { execFile } from 'node:child_process';
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { loadavg, release, totalmem } from 'node:os';
import { dirname, join } from 'node:path';
import { promisify } from 'node:util';
import { setTimeout as sleep } from 'node:timers/promises';
import { test } from '@playwright/test';
import type { Browser, CDPSession, Page } from '@playwright/test';
import type { LiveMeasurement, LiveStats } from '../../src/lib/sw/live-engine';
import { DEFAULT_GRID_DELAY_US, LIVE_DELAY_BUDGET_US } from '../../src/lib/sw/live-scheduler';
import { RecorderFixture, root, useLoopbackApp, signIn, until } from './fixture';
import type { CaptureProperties } from './fixture';
import { clockedDelays, completedExclusions, completedWindow, deliveredRatio, distribution, drawIntervals, failedWindow,
  GRID_WARMUP_TIMEOUT, keyPhases, lateRatio, motionTarget, range, rowVerdict, unaccountedPictures, workerCadence } from './grid-metrics';
import { matchPresentation, parseTrace, presentationWindow } from './presentation-metrics';

const execute = promisify(execFile);
const part5Fixes = process.env.SW_BENCH_PART5_FIXES === '1';
const path = join(root, process.env.SW_BENCH_DEVELOPMENT === '1' ? 'web/.cache/round5-part5-development.json' :
  part5Fixes ? 'web/.cache/grid-fixes-results.json' : 'web/.cache/grid-results.json');
const sampler = join(root, 'web/tests/e2e/darwin-browser-sample.py');
const counts = [4, 6, 9, 10, 12];
const selectedCounts = process.env.SW_BENCH_COUNTS?.split(',').map(Number) ?? counts;
const delays = [0, 15, 30];
const matrixMs = 12_000;
const gateMs = 10 * 60_000;
const baselineDist = join(root, 'web/.cache/avc-baseline');

type Reading = {
  stats: LiveStats[];
  tiles: { width: number; height: number }[];
  devicePixelRatio: number;
  pageWorkMs: number;
  capturedAt: number;
};

async function read(page: Page): Promise<Reading> {
  return page.evaluate(() => {
    const elements = [...document.querySelectorAll('[data-testid="live-lane"]')];
    return {
      stats: elements.flatMap((element) => {
        const value = element.getAttribute('data-stats');
        return value ? [JSON.parse(value)] : [];
      }),
      tiles: elements.map((element) => {
        const canvas = element.querySelector('canvas')!;
        const rect = canvas.getBoundingClientRect();
        return { width: rect.width, height: rect.height };
      }),
      devicePixelRatio,
      pageWorkMs: Number(document.querySelector('[data-page-work-ms]')?.getAttribute('data-page-work-ms')),
      capturedAt: performance.timeOrigin + performance.now(),
    };
  });
}

function mountainMinutes(date: Date) {
  const values = new Intl.DateTimeFormat('en-US', {
    timeZone: 'America/Boise', hour: 'numeric', minute: 'numeric', hourCycle: 'h23',
  }).formatToParts(date);
  return 60 * Number(values.find((value) => value.type === 'hour')?.value) +
    Number(values.find((value) => value.type === 'minute')?.value);
}

function outsideCapture(ms: number) {
  const minute = mountainMinutes(new Date());
  return minute >= 18 * 60 + 15 || minute + Math.ceil(ms / 60_000) < 16 * 60 + 15;
}

async function screenUnlocked() {
  const { stdout } = await execute('ioreg', ['-n', 'Root', '-d1', '-w0']).catch(() => ({ stdout: '' }));
  return /CGSSessionOnConsoleKey"\s*=\s*Yes/.test(stdout) && !/CGSSessionScreenIsLocked"\s*=\s*Yes/.test(stdout);
}

async function processRSS(pids: number[]) {
  if (!pids.length) return null;
  const { stdout } = await execute('ps', ['-o', 'rss=', '-p', pids.join(',')]);
  return stdout.trim().split(/\s+/).map(Number).reduce((sum, size) => sum + size * 1024, 0);
}

async function webKitProcesses() {
  const { stdout } = await execute('ps', ['-axo', 'pid=,ppid=,comm=']);
  const entries = stdout.trim().split('\n').map((line) => {
    const [, pid, parent, command] = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line) ?? [];
    return { pid: Number(pid), parent: Number(parent), command };
  });
  const owned = new Set([process.pid]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const item of entries) if (owned.has(item.parent) && !owned.has(item.pid)) {
      owned.add(item.pid);
      changed = true;
    }
  }
  const executable = '/Playwright.app/Contents/MacOS/Playwright';
  const launcher = entries.find((item) => owned.has(item.pid) && item.command?.endsWith(executable));
  if (!launcher) return [];
  const services = `${launcher.command.slice(0, -executable.length)}/com.apple.WebKit.`;
  // launchd owns the XPC children. Match the installation used by this benchmark.
  return entries.filter(({ pid, command }) => pid === launcher.pid || command?.startsWith(services)).map(({ pid, command }) =>
    ({ id: pid, type: command?.slice(services.length).startsWith('WebContent.') ? 'renderer' : 'browser service' }));
}

type ThreadTime = { id: string; name: string; time_ms: number };

async function threadTimes(processes: { id: number; type: string }[], chromium: boolean) {
  const renderers = processes.filter(({ type }) => type === 'renderer').map(({ id }) => id);
  if (!renderers.length) return;
  const result = await execute('python3', [sampler, 'threads', ...renderers.map(String)]).catch(() => undefined);
  if (!result) return;
  const threads = JSON.parse(result.stdout) as Record<string, ThreadTime[]>;
  for (const pid of renderers) {
    const group = threads[pid] ?? [];
    const worker = group.find(({ name }) => chromium ? /dedicated.?worker/i.test(name) : name === 'WebCore: Worker');
    if (worker) return { pid, worker, page: chromium ? group.find(({ name }) => name === 'CrRendererMain') : group[0] };
  }
}

function threadDelta(before?: ThreadTime, after?: ThreadTime) {
  return before && after && before.id === after.id && after.time_ms >= before.time_ms
    ? after.time_ms - before.time_ms : null;
}

async function monitor(browser: Browser, page: Page, engine: string) {
  const chromium = engine === 'chromium';
  const browserSession = chromium ? await browser.newBrowserCDPSession() : undefined;
  const pageSession = chromium ? await page.context().newCDPSession(page) : undefined;
  if (pageSession) {
    await pageSession.send('Performance.enable', { timeDomain: 'threadTicks' }).catch(() => {});
  }
  async function processes() {
    return (await browserSession?.send('SystemInfo.getProcessInfo'))?.processInfo ?? await webKitProcesses();
  }
  return {
    presentation: (refreshIntervalUs?: number) => browserSession ? presentationTrace(browserSession, refreshIntervalUs) : Promise.resolve(undefined),
    async close() { await pageSession?.detach().catch(() => {}); await browserSession?.detach().catch(() => {}); },
    async threads() { return threadTimes(await processes(), chromium); },
    async hardwareDecoders() {
      const pids = (await processes()).map(({ id }) => String(id));
      if (!pids.length) return null;
      const result = await execute('python3', [sampler, 'decoders', ...pids]).catch(() => undefined);
      return result ? JSON.parse(result.stdout) as { width: number; height: number; codec_type: number; sessions: number }[] : null;
    },
    async pageThreadMs() {
      const result = await pageSession?.send('Performance.getMetrics').catch(() => undefined);
      const value = result?.metrics.find((metric) => metric.name === 'TaskDuration')?.value;
      return value === undefined ? null : value * 1000;
    },
    async memory() {
      const pids = (await processes()).map(({ id }) => id);
      const rss = await processRSS(pids).catch(() => null);
      const heap = await pageSession?.send('Runtime.getHeapUsage').catch(() => undefined);
      return { rss_bytes: rss, process_count: pids.length,
        scope: chromium ? 'Chrome browser process group reported by CDP' : 'WebKit benchmark launcher and its installation’s XPC services',
        page_js_heap_bytes: heap?.usedSize ?? null };
    },
  };
}

async function presentationTrace(cdp: CDPSession, refreshIntervalUs?: number) {
  try {
    await cdp.send('Tracing.start', { categories: 'benchmark,blink,blink.user_timing,viz,graphics.pipeline',
      transferMode: 'ReturnAsStream' });
  } catch {
    return undefined;
  }
  return async () => {
    let completed: ((value: { stream?: string; dataLossOccurred?: boolean }) => void) | undefined;
    const result = new Promise<{ stream?: string; dataLossOccurred?: boolean }>((resolve) => { completed = resolve; });
    const listener = (event: { stream?: string; dataLossOccurred?: boolean }) => completed?.(event);
    cdp.on('Tracing.tracingComplete', listener);
    try {
      await cdp.send('Tracing.end');
      const { stream, dataLossOccurred } = await Promise.race([result, sleep(10_000, { stream: undefined, dataLossOccurred: undefined })]);
      if (!stream) return null;
      const pieces: Buffer[] = [];
      try {
        while (true) {
          const part = await cdp.send('IO.read', { handle: stream });
          pieces.push(Buffer.from(part.data, part.base64Encoded ? 'base64' : 'utf8'));
          if (part.eof) break;
        }
      } finally { await cdp.send('IO.close', { handle: stream }); }
      const events = parseTrace(Buffer.concat(pieces).toString());
      return { ...matchPresentation(events, refreshIntervalUs), data_loss: dataLossOccurred === true };
    } catch {
      return null;
    } finally { cdp.off('Tracing.tracingComplete', listener); }
  };
}

async function resultsFile() {
  return JSON.parse(await readFile(path, 'utf8').catch(() => '{}')) as {
    results?: Record<string, { attempts: RowResult[] }>;
  };
}
async function existing(key: string): Promise<RowResult | undefined> {
  return (await resultsFile()).results?.[key]?.attempts.at(-1);
}
async function publish(key: string, value: RowResult, continued: boolean) {
  await mkdir(dirname(path), { recursive: true });
  const prior = await resultsFile();
  const data = prior.results ? { ...prior, results: prior.results } : {
    darwin: release(), physical_memory_bytes: totalmem(),
    hardware: (await execute('sysctl', ['-n', 'machdep.cpu.brand_string'])).stdout.trim(),
    recorder: 'release, web-ui, test-fixtures', transport: 'loopback',
    minimum_window_ms: matrixMs, draw_budget_us: LIVE_DELAY_BUDGET_US, results: {},
  };
  const results = data.results as NonNullable<typeof prior.results>;
  const attempts = (results[key] ??= { attempts: [] }).attempts;
  if (continued) attempts[attempts.length - 1] = value;
  else attempts.push(value);
  await writeFile(path + '.tmp', JSON.stringify(data, null, 2) + '\n');
  await rename(path + '.tmp', path);
}

async function gate(waitMs = gateMs) {
  const deadline = performance.now() + waitMs;
  let load = loadavg();
  while (load[0] >= 4 && performance.now() < deadline && outsideCapture(45_000)) {
    await sleep(2_000);
    load = loadavg();
  }
  return load;
}

type Case = {
  count: number; delay: number; profile: 'main' | 'sub'; codec: 'avc' | 'hevc'; automatic?: boolean;
  variant?: 'original' | 'rewritten' | 'control' | 'vui-original' | 'vui-rewritten';
  trace?: boolean;
  real?: boolean;
  presentation?: boolean;
  inPhase?: boolean;
  warmupProbe?: boolean;
};
type Observer = Awaited<ReturnType<typeof monitor>>;
type BrowserRun = { browser: Browser; browserName: string; project: string };

async function within<T>(operation: Promise<T>, ms: number, message: string): Promise<T> {
  let timeout: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([operation, new Promise<never>((_, reject) => {
      timeout = setTimeout(() => reject(new Error(message)), ms);
    })]);
  } finally { clearTimeout(timeout); }
}

async function openGrid(page: Page, { count, delay, profile, automatic, trace, real, presentation }: Case) {
  const screen = profile === 'main' ? 'live-grid' : 'live-all';
  const override = automatic && delay * 1000 === DEFAULT_GRID_DELAY_US ? '' : `&delay=${delay}`;
  await page.evaluate((hash) => { location.hash = hash; },
    `${screen}?count=${count}${override}${real && profile === 'main' ? '&profile=main' : ''}&fallback=${automatic ? 'on' : 'off'}&measure=${presentation ? 'presentation' : trace ? 'ticks' : 'draws'}`);
  await until(async () => {
    const reading = await read(page);
    return reading.stats.length === count && reading.stats.every((lane) => lane.scoredDrawn >= 30 && lane.clock) ? true : undefined;
  }, 10_000, GRID_WARMUP_TIMEOUT);
}

async function snapshot(page: Page): Promise<LiveMeasurement> {
  const value = await page.evaluate(() => (window as Window & {
    swMeasureLive?: () => Promise<LiveMeasurement | null> | null;
  }).swMeasureLive?.());
  if (!value?.stats.length) throw new Error('The live worker did not return a measurement.');
  return value;
}

async function measure(page: Page, observer: Observer, target: Case, visible: boolean, admissionLoad: number[],
  captures?: Record<string, CaptureProperties>) {
  const display = await read(page);
  const baseline = await observer.memory();
  const ticks = await observer.pageThreadMs();
  const startThreads = await observer.threads();
  const refreshInterval = target.presentation ? await page.evaluate(() => new Promise<number | undefined>((resolve) => {
    const times: number[] = [];
    const sample = (at: number) => {
      times.push(at);
      if (times.length < 25) { requestAnimationFrame(sample); return; }
      const intervals = times.slice(1).map((time, index) => time - times[index]).sort((a, b) => a - b);
      resolve(intervals[intervals.length >> 1] * 1000 || undefined);
    };
    requestAnimationFrame(sample);
  })) : undefined;
  const unlockedAtStart = !visible || await screenUnlocked();
  const load = loadavg();
  if (!unlockedAtStart || load[0] >= 4 || !outsideCapture(30_000)) {
    return { status: 'invalid' as const, admission_load: admissionLoad, load,
      reason: !unlockedAtStart ? 'Console locked before the window.' :
        load[0] >= 4 ? 'Load rose to 4 or more before the window.' : 'Scheduled capture is near.' };
  }
  const startPresentation = target.presentation ? await observer.presentation(refreshInterval) : undefined;
  const before = await snapshot(page);
  const started = before.stats[0].sampledAtMs;
  let after: LiveMeasurement;
  let endLoad: number[];
  let unlockedAtEnd: boolean;
  let presentation: Awaited<ReturnType<NonNullable<typeof startPresentation>>> | undefined;
  try {
    await sleep(matrixMs);
    after = await snapshot(page);
    endLoad = loadavg();
    unlockedAtEnd = !visible || await screenUnlocked();
    if (startPresentation) await sleep(250);
  } finally { presentation = await startPresentation?.(); }
  const elapsed = after.stats[0].sampledAtMs - started;
  const endThreads = await observer.threads();
  const endTicks = await observer.pageThreadMs();
  const memory = await observer.memory();
  const hardware = await observer.hardwareDecoders();
  const sameRenderer = startThreads?.pid === endThreads?.pid;
  const lanes = after.stats.map((last, index) => {
    const first = before.stats[index];
    const { drawn, received, excluded, dropped, inFlight: in_flight, overdue, carriedIn: carried_in } = after.pictures[index];
    const samples = after.samples[index].filter(({ receipt }) => receipt > first.received);
    const overBudget = samples.filter(({ delayUs }) => delayUs !== null && delayUs > LIVE_DELAY_BUDGET_US).length;
    const unaccounted = unaccountedPictures({ drawn, received, excluded, dropped, in_flight, overdue });

    const decoderSamples = Math.max(1, last.decoderSamples - first.decoderSamples);
    return {
      profile: last.profile, codec: last.codec, width: last.width, height: last.height, reason: last.reason,
      first_picture_ms: last.firstMs, drawn, over_budget: overBudget, received, excluded, in_flight, overdue, dropped, carried_in, unaccounted,
      drawn_fps: workerCadence(drawn, started, last.sampledAtMs),
      delivered_ratio: deliveredRatio({ drawn, received, excluded, in_flight }),
      late_ratio: lateRatio(overBudget, dropped, received, excluded, in_flight, overdue),
      unclocked: samples.filter(({ delayUs }) => delayUs === null).length,
      decoder_errors: last.decoderErrors - first.decoderErrors, playout_delay_us: last.playoutDelayUs,
      ...clockedDelays(first, last, samples),
      ...(target.presentation ? presentationWindow(presentation, index, first.scoredDrawn, last.scoredDrawn, new Set(samples.map(({ draw }) => draw))) : {}),
      draw_interval_us: drawIntervals(samples.map(({ finishedUs }) => finishedUs)),
      draw_us: distribution(samples.map(({ drawUs }) => drawUs)),
      worker_instrumented_ms: last.workerMs - first.workerMs, decoded_bytes: last.decodedBytes,
      compressed_bytes_mean: (last.decoderBytesSum - first.decoderBytesSum) / decoderSamples,
      decoder_pictures_mean: (last.decoderPicturesSum - first.decoderPicturesSum) / decoderSamples,
      canvas_bytes: last.canvasBytes, step_downs: last.stepDowns,
    };
  });
  const captureFor = (index: number) => captures?.[`cam${String(index + 1).padStart(2, '0')}/${target.profile}`];
  const requested = lanes.length === target.count && lanes.every((lane, index) =>
    lane.codec === target.codec && lane.profile === target.profile && before.stats[index].profile === target.profile &&
    lane.playout_delay_us === target.delay * 1000 &&
    (!target.automatic || lane.step_downs === 0) &&
    (captureFor(index) ? lane.width === captureFor(index)?.width && lane.height === captureFor(index)?.height :
      target.profile === 'main' ? lane.width === 3840 && lane.height === 2160 : lane.width === 640 && lane.height === (target.variant?.startsWith('vui-') ? 480 : 360)));
  const passed = requested && lanes.every(motionTarget);
  return {
    worker_start_ms: started, window_ms: elapsed, lanes, admission_load: admissionLoad, load, end_load: endLoad,
    ...completedWindow(passed, elapsed >= matrixMs, unlockedAtEnd, load[0], endLoad[0]),
    captures,
    draw_delays_us: target.real ? after.samples.flatMap((samples, index) =>
      samples.flatMap(({ receipt, delayUs }) => receipt > before.stats[index].received ? delayUs ?? [] : [])) : undefined,
    key_phase: target.real || target.inPhase ? keyPhases(after.keyArrivalsUs) : undefined,
    tiles_css_px: display.tiles, device_pixel_ratio: display.devicePixelRatio,
    page_thread_cpu_ms: (sameRenderer ? threadDelta(startThreads?.page, endThreads?.page) : null) ??
      (ticks === null || endTicks === null ? null : endTicks - ticks),
    worker_thread_cpu_ms: sameRenderer ? threadDelta(startThreads?.worker, endThreads?.worker) : null,
    apple_avd_sessions: hardware, baseline, memory,
    visible_screen: visible ? { unlockedAtStart, unlockedAtEnd } : undefined,
    presentation: target.presentation ? { refresh: visible ? 'visible' : 'headless', ...presentation } : undefined,
    trace: target.trace ? { ticks: after.ticks, samples: after.samples } : undefined,
  };
}

type WarmupFailure = {
  lanes: LiveStats[];
  apple_avd_sessions: Awaited<ReturnType<Observer['hardwareDecoders']>>;
  observed_at_ms: number;
  worker_probe?: Awaited<ReturnType<typeof probeWarmupWorker>>;
};
type Trial = Awaited<ReturnType<typeof measure>> |
  { status: 'invalid' | 'miss'; reason: string; admission_load: number[]; load: number[];
    captures?: Record<string, CaptureProperties>; warmup?: WarmupFailure };
type Measured = Extract<Trial, { lanes: unknown }>;

function summarize(windows: Trial[]) {
  const valid = windows.filter((w): w is Measured => 'lanes' in w && w.status !== 'invalid');
  const get = (fn: (window: Measured) => number | null) => range(valid.flatMap((window) => fn(window) ?? []));
  const worst = (window: Measured, metric: 'delay_us' | 'draw_us') => {
    const values = window.lanes.flatMap((lane) => lane[metric]?.p99 ?? []);
    return values.length ? Math.max(...values) : null;
  };
  return {
    passing_windows: valid.filter(({ status }) => status === 'pass').length,
    valid_windows: windows.filter(({ status }) => status !== 'invalid').length,
    invalid_windows: windows.filter(({ status }) => status === 'invalid').length,
    completed_exclusions: completedExclusions(windows),
    worst_fps: get((row) => Math.min(...row.lanes.map(({ drawn_fps }) => drawn_fps))),
    worst_late: get((row) => Math.max(...row.lanes.map(({ late_ratio }) => late_ratio))),
    delay_p99_us: get((row) => worst(row, 'delay_us')), draw_p99_us: get((row) => worst(row, 'draw_us')),
    decoder_bytes: get((row) => Math.max(...row.lanes.map(({ compressed_bytes_mean }) => compressed_bytes_mean))),
    decoder_pictures: get((row) => Math.max(...row.lanes.map(({ decoder_pictures_mean }) => decoder_pictures_mean))),
    page_cpu_ms: get((row) => row.page_thread_cpu_ms), worker_cpu_ms: get((row) => row.worker_thread_cpu_ms),
    rss_bytes: get((row) => row.memory.rss_bytes),
  };
}
type RowResult = {
  case: Case; browser: string; commit: string; verdict: ReturnType<typeof rowVerdict>;
  required_windows: number; required_passing: number;
  recorder: 'release, web-ui, test-fixtures';
  windows: Trial[]; summary: ReturnType<typeof summarize>; blocked?: string;
};

async function nativeWorkerStack(observer: Observer) {
  const threads = await observer.threads();
  if (!threads) return { outcome: 'worker thread unavailable' };
  try {
    const { stdout } = await execute('/usr/bin/sample', [String(threads.pid), '1', '5', '-file', '/dev/stdout'],
      { timeout: 5_000, maxBuffer: 8 * 1024 * 1024 });
    const lines = stdout.split('\n');
    const start = lines.findIndex((line) => /^\s*\d+\s+Thread.*WebCore: Worker/.test(line));
    if (start < 0) return { outcome: 'worker stack unavailable' };
    const end = lines.findIndex((line, index) => index > start && /^\s*\d+\s+Thread/.test(line));
    const symbols = lines.slice(start + 1, end < 0 ? undefined : end).flatMap((line) => {
      const frame = /^[+!|:\s]*(\d+)\s+(.+?)\s+\(in ([^)]+)\)/.exec(line);
      return frame ? [{ samples: Number(frame[1]), symbol: frame[2], image: frame[3] }] : [];
    }).slice(0, 48);
    return { outcome: symbols.length ? 'sampled' : 'worker stack unavailable', symbols };
  } catch {
    return { outcome: 'native sample failed' };
  }
}

async function probeWarmupWorker(page: Page, observer: Observer) {
  const [reply, stack] = await Promise.all([
    within(snapshot(page), 2_000, 'The worker did not respond.').then((sample) => sample.stats[0].sampledAtMs, () => null),
    nativeWorkerStack(observer).catch(() => ({ outcome: 'native sample failed' })),
  ]);
  return { measured_at_ms: reply, stack };
}

async function windowInFreshSession(run: BrowserRun, target: Case, admission: number[]): Promise<Trial> {
  const variant = target.variant;
  const mix = target.real ? target.codec === 'hevc' ? 'camera-hevc' : 'camera-h264' : target.codec === 'hevc' ? 'h265' :
    variant === 'control' ? 'h264-control' : variant?.startsWith('vui-') ? 'h264-vui' : 'h264';
  let fixture: RecorderFixture;
  try { fixture = await RecorderFixture.start(target.count, mix, false, true, target.inPhase); }
  catch (error) {
    const reason = target.real || !(error instanceof Error) ? 'The loopback recorder fixture failed to start.' : error.message.split('\n')[0];
    return { ...failedWindow(false, reason), load: loadavg(), admission_load: admission };
  }
  let stage = 'context creation';
  let warmup: WarmupFailure | undefined;
  try {
    const context = await run.browser.newContext({ viewport: { width: 1600, height: 1450 }, deviceScaleFactor: 2,
      ignoreHTTPSErrors: true, serviceWorkers: 'block' });
    try {
      stage = 'sign-in';
      await useLoopbackApp(context, fixture.origin, variant?.endsWith('original') ? baselineDist : undefined);
      const page = await context.newPage();
      await signIn(page, fixture.origin, await fixture.invitation(), 'Grid measurement');
      const observer = await monitor(run.browser, page, run.browserName);
      try {
        stage = 'grid warm-up';
        await within(openGrid(page, target), 15_000, 'The browser stopped responding during grid warm-up.');
        stage = 'measurement';
        return await within(measure(page, observer, target, run.project === 'chrome-visible', admission, fixture.captureProperties),
          45_000, 'The browser or media worker stopped responding during measurement.');
      } catch (error) {
        const observedAt = Date.now();
        const [reading, hardware, workerProbe] = await Promise.all([
          within(read(page), 2_000, 'The browser did not return diagnostic counters.').catch(() => undefined),
          within(observer.hardwareDecoders(), 2_000, 'The browser did not return hardware session counts.').catch(() => null),
          target.warmupProbe ? probeWarmupWorker(page, observer) : undefined,
        ]);
        warmup = { lanes: reading?.stats ?? [], apple_avd_sessions: hardware, observed_at_ms: observedAt, worker_probe: workerProbe };
        throw error;
      } finally { await observer.close(); }
    } finally { await context.close(); }
  } catch (error) {
    const reason = !target.real && error instanceof Error ? error.message.split('\n')[0] :
      `The browser or worker failed during ${stage} after the private fixture started.`;
    return { ...failedWindow(true, reason), load: loadavg(), admission_load: admission, captures: fixture.captureProperties, warmup };
  } finally { await fixture.close(); }
}

async function collectWindow(run: BrowserRun, key: string, target: Case, windows: Trial[], available: boolean) {
  let blocked: string | undefined;
  let valid = false;
  for (let retry = 0; retry < 4; retry++) {
    if (!available || !outsideCapture(60_000) || (run.project === 'chrome-visible' && !await screenUnlocked())) {
      blocked = !available ? 'A preceding row exhausted admission.' : !outsideCapture(60_000) ?
        'Scheduled capture prevented admission.' : 'The console was locked.';
      break;
    }
    const admission = await gate();
    if (admission[0] >= 4) {
      windows.push({ status: 'invalid', load: admission, admission_load: admission, reason: 'Ten-minute load gate expired.' });
      blocked = 'Ten-minute load gate expired.';
      break;
    }
    try {
      const window = await windowInFreshSession(run, target, admission);
      windows.push(window);
      if (window.status !== 'invalid') { valid = true; break; }
      if (('visible_screen' in window && window.visible_screen?.unlockedAtEnd === false) ||
          ('reason' in window && window.reason?.includes('Console locked'))) {
        blocked = 'The console locked during collection.';
        break;
      }
    } catch (error) {
      const reason = target.real ? 'The browser or worker failed after the private fixture started.' :
        error instanceof Error ? error.message.split('\n')[0] : 'The browser or worker failed after the fixture started.';
      windows.push({ ...failedWindow(true, reason), load: loadavg(), admission_load: admission });
      console.log(`${key}: session error: ${reason}`);
      valid = true;
      break;
    }
  }
  if (!valid) blocked ??= 'A window ran out of retries.';
  return blocked;
}

async function measureRows(run: BrowserRun, cases: { key: string; target: Case }[], required = 3, passing = required, available = true) {
  const commit = (await execute('git', ['rev-parse', 'HEAD'], { cwd: root })).stdout.trim();
  const rows = await Promise.all(cases.map(async ({ key, target }) => {
    const prior = await existing(key);
    const continued = process.env.SW_BENCH_RESUME === '1' && prior?.commit === commit;
    return { key, target, continued, windows: continued ? [...prior.windows] : [] as Trial[] };
  }));
  let blocked: string | undefined;
  const results = new Map<string, RowResult>();
  async function save(row: (typeof rows)[number]) {
    const { key, target, windows, continued } = row;
    const summary = summarize(windows);
    const result: RowResult = { case: target, browser: run.browser.version(), commit, recorder: 'release, web-ui, test-fixtures',
      required_windows: required, required_passing: passing, verdict: rowVerdict(windows.map((w) => w.status), required, passing),
      windows, summary, blocked: summary.valid_windows < required ? blocked : undefined };
    await publish(key, result, continued || results.has(key));
    results.set(key, result);
  }
  // Complete one window of each hold before collecting their next windows.
  // Resume at the first incomplete slot and preserve earlier windows in order.
  for (let sequence = 0; sequence < required && !blocked; sequence++) {
    for (const row of rows) {
      if (row.windows.filter(({ status }) => status !== 'invalid').length > sequence) continue;
      blocked = await collectWindow(run, row.key, row.target, row.windows, available);
      if (part5Fixes && row.windows.some(({ status }) => status === 'miss')) blocked = 'Stopped at the first scored miss.';
      await save(row);
      if (blocked) break;
    }
  }
  for (const row of rows) {
    if (!results.has(row.key)) await save(row);
    const { verdict, summary, blocked } = results.get(row.key)!;
    console.log(`${row.key}: ${verdict}, ${summary.passing_windows}/${summary.valid_windows} valid passed, ${summary.invalid_windows} excluded${blocked ? ` (${blocked})` : ''}`);
  }
  return [...results.values()];
}

async function measureRow(run: BrowserRun, key: string, target: Case, available = true, required = 3, passing = required) {
  return (await measureRows(run, [{ key, target }], required, passing, available))[0];
}

test('checks AVC headers before and after rewriting', async ({ browser, browserName }, info) => {
  test.setTimeout(120 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  test.skip(run.project === 'chrome-visible', 'The visible capacity command runs the selected grid rows only.');
  let available = true;
  for (const variant of ['vui-original', 'vui-rewritten', 'original', 'rewritten', 'control'] as const) {
    for (const profile of ['main', 'sub'] as const) {
      const row = await measureRow(run, `${run.project}-avc-${variant}-${profile}`,
        { count: 1, codec: 'avc', profile, delay: 0, variant }, available);
      if (row.blocked?.includes('load gate')) available = false;
    }
  }
});

test('compares twelve AVC sub streams', async ({ browser, browserName }, info) => {
  test.skip(info.project.name !== 'chrome', 'The comparison is one headless Chrome sub-stream row.');
  test.setTimeout(60 * 60_000);
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  await measureRow({ browser, browserName, project: info.project.name }, `chrome-avc-12-sub-${delay}ms`,
    { count: 12, codec: 'avc', profile: 'sub', delay });
});

test('checks headless Chrome presentation timing', async ({ browser, browserName }, info) => {
  test.skip(info.project.name !== 'chrome', 'The presentation method is for Chrome.');
  test.setTimeout(60 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  const row = await measureRow(run, 'chrome-hevc-10-presentation', { count: 10, codec: 'hevc', profile: 'main', delay, presentation: true });
  if (part5Fixes && row.verdict !== 'pass') throw new Error(`Chrome presentation regression: ${row.verdict}.`);
});

test('checks visible Chrome presentation timing', async ({ browser, browserName }, info) => {
  test.skip(info.project.name !== 'chrome-visible' || !await screenUnlocked(), 'This measurement needs the owner at an unlocked console.');
  test.setTimeout(60 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  await measureRow(run, 'chrome-visible-hevc-10-presentation',
    { count: 10, codec: 'hevc', profile: 'main', delay, presentation: true });
});

test('diagnoses one real HEVC view', async ({ browser, browserName }, info) => {
  test.skip(info.project.name === 'chrome-visible' || info.project.use.headless === false, 'Private captures run headless.');
  test.setTimeout(60 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  for (const profile of ['main', 'sub'] as const) {
    await measureRow(run, `${run.project}-hevc-1-camera-${profile}`,
      { count: 1, codec: 'hevc', profile, delay: 0, real: true });
  }
});

test('measures private loopback captures', async ({ browser, browserName }, info) => {
  test.setTimeout(120 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  test.skip(run.project === 'chrome-visible' || info.project.use.headless === false, 'Private captures run headless.');
  const codecs = ['avc', 'hevc'] as const;
  for (const codec of codecs) {
    await measureRows(run, delays.map((delay) => ({
      key: `${run.project}-${codec}-10-${delay}ms-camera`,
      target: { count: 10, codec, profile: 'main', delay, real: true },
    })), 6, 5);
  }

});

test('checks the part five fixes at the default hold', async ({ browser, browserName }, info) => {
  test.skip(!part5Fixes || info.project.name === 'chrome-visible' || info.project.use.headless === false,
    'The part five fixes use dedicated headless regression rows.');
  test.setTimeout(60 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  for (const codec of ['avc', 'hevc'] as const) {
    const key = `${run.project}-${codec}-10-${delay}ms-camera`;
    const row = await measureRow(run, key, { count: 10, codec, profile: 'main', delay, real: true });
    if (row.verdict !== 'pass') throw new Error(`${key} regression: ${row.verdict}.`);
  }
});

test('diagnoses twelve synthetic WebKit HEVC views', async ({ browser, browserName }, info) => {
  test.skip(info.project.name !== 'webkit', 'This diagnostic reproduces the WebKit twelve-view warm-up.');
  test.setTimeout(120 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  for (const inPhase of [true, false]) {
    await measureRow(run, `webkit-hevc-12-${delay}ms${inPhase ? '-in-phase' : ''}`,
      { count: 12, profile: 'main', codec: 'hevc', delay, inPhase }, true, 6, 5);
  }
});

test('traces the WebKit twelve-view warm-up failure', async ({ browser, browserName }, info) => {
  test.skip(info.project.name !== 'webkit', 'The worker-thread probe is for the synthetic WebKit failure.');
  test.setTimeout(60 * 60_000);
  const run = { browser, browserName, project: info.project.name };
  const delay = DEFAULT_GRID_DELAY_US / 1000;
  await measureRow(run, `webkit-hevc-12-${delay}ms-in-phase-worker-probe`,
    { count: 12, profile: 'main', codec: 'hevc', delay, inPhase: true, warmupProbe: true });
});

for (const codec of ['hevc', 'avc'] as const) {
  test(`measures the ${codec} headless grid`, async ({ browser, browserName }, info) => {
    test.skip(info.project.name === 'chrome-visible', 'The visible project uses selected qualifying rows.');
    test.setTimeout(600 * 60_000);
    const run = { browser, browserName, project: info.project.name };
    const selectedDelays = process.env.SW_BENCH_DELAYS?.split(',').map(Number) ?? delays;
    let available = true;
    for (const count of counts.filter((n) => selectedCounts.includes(n))) {
      for (const delay of delays.filter((ms) => selectedDelays.includes(ms))) {
        if (count !== 10 && delay * 1000 !== DEFAULT_GRID_DELAY_US) continue;
        const row = await measureRow(run, `${run.project}-${codec}-${count}-${delay}ms`, { count, codec, profile: 'main', delay }, available);
        if (row.blocked?.includes('load gate')) available = false;
      }
    }
  });

  test(`checks the ${codec} automatic ten-view grid`, async ({ browser, browserName }, info) => {
    test.skip(info.project.name === 'chrome-visible', 'The visible project uses selected qualifying rows.');
    test.setTimeout(60 * 60_000);
    const run = { browser, browserName, project: info.project.name };
    const delay = DEFAULT_GRID_DELAY_US / 1000;
    await measureRow(run, `${run.project}-${codec}-10-automatic`, { count: 10, codec, profile: 'main', delay, automatic: true });
  });

  test(`measures the qualifying visible ${codec} rows`, async ({ browser, browserName }, info) => {
    test.skip(info.project.name !== 'chrome-visible', 'Run the visible benchmark command with the owner at the console.');
    test.skip(!await screenUnlocked(), 'The Mac console is locked.');
    test.setTimeout(150 * 60_000);
    const run = { browser, browserName, project: info.project.name };
    for (const count of [10, 12]) {
      for (const delay of delays) {
        if ((await existing(`chrome-${codec}-${count}-${delay}ms`))?.verdict !== 'pass') continue;
        await measureRow(run, `chrome-visible-${codec}-${count}-${delay}ms`, { count, codec, profile: 'main', delay, presentation: true });
      }
    }
    const delay = DEFAULT_GRID_DELAY_US / 1000;
    if ((await existing(`chrome-${codec}-10-automatic`))?.verdict === 'pass') await measureRow(run, `chrome-visible-${codec}-10-automatic`,
      { count: 10, codec, profile: 'main', delay, automatic: true, presentation: true });
  });
}
