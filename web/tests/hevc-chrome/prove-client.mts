// Runs the client's own Decoder class, bundled with and without the HEVC VPS rewrite, on capture samples in memory.
// Nothing is drawn, read back or written to disk except the two bundles under web/.cache.
// Usage: node tests/hevc-chrome/prove-client.mts chrome|webkit <clip.mp4>... (COUNT=n limits the pictures per clip, default 240).
// "before" is the same Decoder with the HEVC rewrite stubbed out, so the two bundles differ only by the fix.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from '@playwright/test';
import { build } from 'vite';
import { readMp4 } from './mp4.mjs';

const OUT = fileURLToPath(new URL('../../.cache/hevc-chrome/', import.meta.url));
for (const which of ['before', 'after']) {
  await build({
    // The project's Vite config in its shipped mode, so the bundles get its `define`s (`__SW_TEST_HOOKS__` off) and the
    // decoder runs as the shipped build runs it.
    configFile: fileURLToPath(new URL('../../vite.config.ts', import.meta.url)), mode: 'release', logLevel: 'warn',
    plugins: which === 'after' ? [] : [{ name: 'without-hevc-rewrite', enforce: 'pre', transform(_source: string, id: string) {
      if (id.endsWith('/sw/hevc-vps.ts')) return 'export const rewriteHevcDescription = (data) => data; export const rewriteHevcSample = (data) => data;';
    } }],
    build: { lib: { entry: fileURLToPath(new URL('../../src/lib/sw/decoder.ts', import.meta.url)), formats: ['es'], fileName: () => `decoder-${which}.js` },
      outDir: OUT + which, emptyOutDir: true, minify: false },
  });
}

const ORIGIN = 'http://127.0.0.1:47123';
const ARGS = [
  '--proxy-server=http://127.0.0.1:9',
  '--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1',
  '--disable-quic',
  '--disable-background-networking',
  '--disable-component-update',
  '--no-first-run',
];
const allowed = (url: string) => /^(data:|blob:|about:blank)/.test(url) || /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?\//.test(url);
const COUNT = Number(process.env.COUNT ?? 240);

function pack(path: string) {
  const m = readMp4(path);
  const parts: Uint8Array[] = [];
  const head = Buffer.alloc(4); head.writeUInt32BE(m.hvcC.length); parts.push(head, m.hvcC);
  for (const s of m.samples.slice(0, COUNT)) { const h = Buffer.alloc(5); h[0] = s.key ? 1 : 0; h.writeUInt32BE(s.data.length, 1); parts.push(h, s.data); }
  return { width: m.width, height: m.height, body: Buffer.concat(parts) };
}

const engine = process.argv[2];
const clips = process.argv.slice(3);
const browser = engine === 'webkit' ? await webkit.launch({ headless: true }) : await chromium.launch({ channel: 'chrome', headless: true, args: ARGS });
const files = new Map<string, { type: string; body: Buffer }>();
for (const which of ['before', 'after']) files.set(`/decoder-${which}.js`, { type: 'text/javascript', body: readFileSync(`${OUT}${which}/decoder-${which}.js`) });
const dims: Record<string, [number, number]> = {};
clips.forEach((clip, i) => { const p = pack(clip); files.set(`/clip${i}`, { type: 'application/octet-stream', body: p.body }); dims[`/clip${i}`] = [p.width, p.height]; });

const context = await browser.newContext();
const blocked: string[] = [];
await context.route('**/*', (route) => {
  const url = route.request().url();
  if (!allowed(url)) { blocked.push(url); return route.abort(); }
  const path = new URL(url).pathname;
  if (path === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>t</title>' });
  const file = files.get(path);
  return file ? route.fulfill({ contentType: file.type, body: file.body }) : route.fulfill({ status: 404, body: '' });
});
const page = await context.newPage();
await page.goto(ORIGIN + '/');
const results = [];
for (const [path, [width, height]] of Object.entries(dims)) for (const which of ['before', 'after']) {
  results.push({ clip: `${width}x${height}`, decoder: which, ...(await page.evaluate(async ({ path, which, width, height }) => {
    const { Decoder } = await import(`/decoder-${which}.js`);
    const buf = new Uint8Array(await (await fetch(path)).arrayBuffer());
    const dv = new DataView(buf.buffer);
    const cl = dv.getUint32(0); const config = buf.slice(4, 4 + cl);
    const samples: { key: boolean; data: Uint8Array }[] = [];
    for (let o = 4 + cl; o < buf.length;) { const l = dv.getUint32(o + 1); samples.push({ key: buf[o] === 1, data: buf.slice(o + 5, o + 5 + l) }); o += 5 + l; }
    let frames = 0; let run = 0; let best = 0; let last = 0; let wrongSize = 0; let failure: string | null = null;
    const decoder = new Decoder((frame: VideoFrame, info: { sequence: number }) => {
      frames++;
      if (frame.codedWidth !== width || frame.codedHeight !== height) wrongSize++;
      run = info.sequence === last + 1 ? run + 1 : 1; last = info.sequence; best = Math.max(best, run);
      frame.close();
    }, (error: Error, diagnostic?: { stage: string }) => { failure ??= `${diagnostic?.stage ?? ''} ${error.name}: ${error.message}`; },
    undefined, undefined, false, undefined, true);
    for (let i = 0; i < samples.length && !failure; i++) {
      const ptsUs = i * 33_333;
      decoder.push({ kind: 'picture', sequence: i + 1, ptsUs, dtsUs: ptsUs, arrivalUs: ptsUs, captureUs: null, ageUs: 0,
        key: samples[i].key, reset: i === 0, still: false, liveEdge: true, codec: 'hevc', width, height, config, data: samples[i].data });
      while (decoder.length > 16 && !failure) await new Promise((r) => setTimeout(r, 2));
    }
    try { if (!failure) await decoder.drain(); } catch (e) { failure ??= String(e); }
    await new Promise((r) => setTimeout(r, 200));
    decoder.clear();
    return { submitted: samples.length, frames, consecutive: best, wrongSize, failure };
  }, { path, which, width, height })) });
}
await context.close();
console.log(JSON.stringify({ engine, version: browser.version(), blocked, results }, null, 1));
await browser.close();
