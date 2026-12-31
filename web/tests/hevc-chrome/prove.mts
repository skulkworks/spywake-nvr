// Feeds capture samples to WebCodecs and <video> in headless browsers, in memory only. No pictures are drawn, read or saved.
// Usage: node tests/hevc-chrome/prove.mts webcodecs|webkit|video|stderr <clip.mp4>...
// Chrome uses a dead loopback proxy, blocks resolution of other hosts and disables QUIC.
import { chromium, webkit, type Browser, type Page } from '@playwright/test';
import { readMp4 } from './mp4.mjs';
import { inspectHevcVps, rewriteHevcDescription, rewriteHevcSample, rewriteHevcVps } from '../../src/lib/sw/hevc-vps.ts';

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

// Re-encodes a VPS from its RBSP with no change: the control for the escaping round trip.
function reencodeVps(vps: Uint8Array) {
  const { header, rbsp } = inspectHevcVps(vps);
  const out = [...header]; let zeroes = 0;
  for (const b of rbsp) { if (zeroes === 2 && b <= 3) { out.push(3); zeroes = 0; } out.push(b); zeroes = b === 0 ? zeroes + 1 : 0; }
  return Uint8Array.from(out);
}
function mapVps(config: Uint8Array, f: (v: Uint8Array) => Uint8Array) {
  const c = Uint8Array.from(config);
  for (let a = 0, o = 23; a < c[22]; a++) {
    const t = c[o] & 63; const n = c[o + 1] * 256 + c[o + 2]; o += 3;
    for (let u = 0; u < n; u++) { const l = c[o] * 256 + c[o + 1]; if (t === 32) { const v = f(c.subarray(o + 2, o + 2 + l)); if (v.length !== l) throw new Error('length'); c.set(v, o + 2); } o += 2 + l; }
  }
  return c;
}
function mapSampleVps(s: Uint8Array, f: (v: Uint8Array) => Uint8Array) {
  const c = Uint8Array.from(s);
  for (let o = 0; o + 4 < c.length;) {
    const l = ((c[o] << 24) | (c[o + 1] << 16) | (c[o + 2] << 8) | c[o + 3]) >>> 0;
    if (((c[o + 4] >> 1) & 63) === 32) { const v = f(c.subarray(o + 4, o + 4 + l)); if (v.length !== l) throw new Error('length'); c.set(v, o + 4); }
    o += 4 + l;
  }
  return c;
}
// Keeps vps_extension_flag = 1 but supplies an Annex F vps_extension() long enough for Chromium to finish parsing:
// alignment ones, splitting_flag, 16 scalability_mask_flag bits and vps_nuh_layer_id_present_flag, all zero.
function padExtension(vps: Uint8Array) {
  const { header, rbsp, extensionOffset } = inspectHevcVps(vps);
  const bits: number[] = [];
  for (let i = 0; i <= extensionOffset; i++) bits.push((rbsp[i >> 3] >> (7 - (i & 7))) & 1);
  while (bits.length % 8) bits.push(1);
  for (let i = 0; i < 18; i++) bits.push(0);
  bits.push(1);
  while (bits.length % 8) bits.push(0);
  const out = [...header]; let zeroes = 0;
  for (let i = 0; i < bits.length; i += 8) {
    let b = 0; for (let j = 0; j < 8; j++) b = b * 2 + bits[i + j];
    if (zeroes === 2 && b <= 3) { out.push(3); zeroes = 0; } out.push(b); zeroes = b === 0 ? zeroes + 1 : 0;
  }
  return Uint8Array.from(out);
}
// The camera's pattern: vps_extension_flag = 1 followed by one vps_extension_data_flag = 0.
function cameraPattern(vps: Uint8Array) {
  const { header, rbsp, extensionOffset } = inspectHevcVps(vps);
  const bits: number[] = [];
  for (let i = 0; i < extensionOffset; i++) bits.push((rbsp[i >> 3] >> (7 - (i & 7))) & 1);
  bits.push(1, 0, 1);
  while (bits.length % 8) bits.push(0);
  const out = [...header]; let zeroes = 0;
  for (let i = 0; i < bits.length; i += 8) {
    let b = 0; for (let j = 0; j < 8; j++) b = b * 2 + bits[i + j];
    if (zeroes === 2 && b <= 3) { out.push(3); zeroes = 0; } out.push(b); zeroes = b === 0 ? zeroes + 1 : 0;
  }
  return Uint8Array.from(out);
}
function resizeConfigVps(c: Uint8Array, f: (v: Uint8Array) => Uint8Array) {
  const parts: number[] = [...c.subarray(0, 23)];
  let o = 23;
  for (let a = 0; a < c[22]; a++) {
    const t = c[o] & 63; const n = c[o + 1] * 256 + c[o + 2]; parts.push(...c.subarray(o, o + 3)); o += 3;
    for (let u = 0; u < n; u++) { const l = c[o] * 256 + c[o + 1]; const unit = c.subarray(o + 2, o + 2 + l); const v = t === 32 ? f(unit) : unit; parts.push(v.length >> 8, v.length & 255, ...v); o += 2 + l; }
  }
  return Uint8Array.from(parts);
}
function resizeSampleVps(s: Uint8Array, f: (v: Uint8Array) => Uint8Array) {
  const parts: Buffer[] = [];
  for (let o = 0; o + 4 < s.length;) {
    const l = ((s[o] << 24) | (s[o + 1] << 16) | (s[o + 2] << 8) | s[o + 3]) >>> 0;
    const unit = s.subarray(o + 4, o + 4 + l); const v = ((unit[0] >> 1) & 63) === 32 ? f(unit) : unit;
    const h = Buffer.alloc(4); h.writeUInt32BE(v.length); parts.push(h, Buffer.from(v)); o += 4 + l;
  }
  return new Uint8Array(Buffer.concat(parts));
}
const same = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((x, i) => x === b[i]);

type Variant = { name: string; config: Uint8Array; samples: { data: Uint8Array; key: boolean }[] };
function pack(v: Variant) {
  const parts: Uint8Array[] = [];
  const head = new Uint8Array(4); new DataView(head.buffer).setUint32(0, v.config.length); parts.push(head, v.config);
  for (const s of v.samples) { const h = new Uint8Array(5); h[0] = s.key ? 1 : 0; new DataView(h.buffer).setUint32(1, s.data.length); parts.push(h, s.data); }
  return Buffer.concat(parts);
}

function variants(path: string, count: number) {
  const m = readMp4(path);
  const samples = m.samples.slice(0, count);
  const fixedConfig = rewriteHevcDescription(m.hvcC);
  const fixedSamples = samples.map((s) => ({ ...s, data: rewriteHevcSample(s.data, 4) }));
  const controlConfig = mapVps(m.hvcC, reencodeVps);
  const controlSamples = samples.map((s) => ({ ...s, data: mapSampleVps(s.data, reencodeVps) }));
  const list: Variant[] = [
    { name: 'original', config: m.hvcC, samples },
    { name: 'control: VPS re-encoded unchanged', config: controlConfig, samples: controlSamples },
    { name: 'VPS extension cleared in description and in-band', config: fixedConfig, samples: fixedSamples },
    { name: 'cleared in description only', config: fixedConfig, samples },
    { name: 'cleared in-band only', config: m.hvcC, samples: fixedSamples },
    { name: 'IDR alone, cleared', config: fixedConfig, samples: fixedSamples.slice(0, 1) },
    { name: 'IDR alone, original', config: m.hvcC, samples: samples.slice(0, 1) },
    { name: 'flag kept, Annex F extension padded so Chromium can parse it', config: resizeConfigVps(m.hvcC, padExtension),
      samples: samples.map((s) => ({ ...s, data: resizeSampleVps(s.data, padExtension) })) },
    { name: 'camera pattern written into the VPS', config: resizeConfigVps(m.hvcC, cameraPattern),
      samples: samples.map((s) => ({ ...s, data: resizeSampleVps(s.data, cameraPattern) })) },
    { name: 'camera pattern, then cleared by the client rewrite', config: rewriteHevcDescription(resizeConfigVps(m.hvcC, cameraPattern)),
      samples: samples.map((s) => ({ ...s, data: rewriteHevcSample(resizeSampleVps(s.data, cameraPattern), 4) })) },
  ];
  const facts = {
    controlIdenticalToOriginal: same(controlConfig, m.hvcC) && controlSamples.every((s, i) => same(s.data, samples[i].data)),
    descriptionBytesChanged: [...m.hvcC].filter((b, i) => b !== fixedConfig[i]).length,
    keySamples: samples.filter((s) => s.key).length,
  };
  return { m, list, facts };
}

async function decode(page: Page, url: string, width: number, height: number) {
  return page.evaluate(async ({ url, width, height }) => {
    const buf = new Uint8Array(await (await fetch(url)).arrayBuffer());
    const dv = new DataView(buf.buffer);
    const cl = dv.getUint32(0); const config = buf.subarray(4, 4 + cl);
    const samples: { key: boolean; data: Uint8Array }[] = [];
    for (let o = 4 + cl; o < buf.length;) { const key = buf[o] === 1; const l = dv.getUint32(o + 1); samples.push({ key, data: buf.subarray(o + 5, o + 5 + l) }); o += 5 + l; }
    const p = config[1], comp = (() => { let c = 0; for (let bit = 0; bit < 32; bit++) c = (c * 2 + ((config[5 - (bit >> 3)] >> (bit % 8)) & 1)) >>> 0; return c; })();
    const codec = `hvc1.${p & 31}.${comp.toString(16).toUpperCase()}.${p & 32 ? 'H' : 'L'}${config[12]}.0`;
    const cfg: VideoDecoderConfig = { codec, codedWidth: width, codedHeight: height, description: config, optimizeForLatency: true };
    const supported = (await VideoDecoder.isConfigSupported(cfg)).supported;
    let frames = 0; let first: string | null = null; let error: string | null = null; let consecutive = 0; let best = 0; let lastTs = -1;
    const dec = new VideoDecoder({
      output: (f) => { frames++; if (!first) first = `${f.codedWidth}x${f.codedHeight}`; consecutive = f.timestamp === lastTs + 1 ? consecutive + 1 : 1; best = Math.max(best, consecutive); lastTs = f.timestamp; f.close(); },
      error: (e) => { error ??= `${e.name}: ${e.message}`; },
    });
    dec.configure(cfg);
    for (let i = 0; i < samples.length && !error; i++) {
      dec.decode(new EncodedVideoChunk({ type: samples[i].key ? 'key' : 'delta', timestamp: i, data: samples[i].data }));
      while (dec.decodeQueueSize > 8 && !error) await new Promise((r) => setTimeout(r, 2));
    }
    try { if (!error) await dec.flush(); } catch (e) { error ??= String(e); }
    if (dec.state !== 'closed') dec.close();
    return { codec, supported, submitted: samples.length, frames, consecutive: best, coded: first, error };
  }, { url, width, height });
}

async function open(browser: Browser, files: Map<string, Buffer>) {
  const context = await browser.newContext();
  const blocked: string[] = [];
  await context.route('**/*', async (route) => {
    const url = route.request().url();
    if (!allowed(url)) { blocked.push(url); return route.abort(); }
    const path = new URL(url).pathname;
    if (path === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>t</title>' });
    const body = files.get(path);
    if (!body) return route.fulfill({ status: 404, body: '' });
    const range = route.request().headers()['range']?.match(/bytes=(\d+)-(\d*)/);
    if (range) {
      const start = Number(range[1]); const end = range[2] ? Math.min(Number(range[2]), body.length - 1) : body.length - 1;
      return route.fulfill({ status: 206, headers: { 'content-type': path.endsWith('.mp4') ? 'video/mp4' : 'application/octet-stream', 'accept-ranges': 'bytes', 'content-range': `bytes ${start}-${end}/${body.length}` }, body: body.subarray(start, end + 1) });
    }
    return route.fulfill({ status: 200, headers: { 'content-type': path.endsWith('.mp4') ? 'video/mp4' : 'application/octet-stream', 'accept-ranges': 'bytes' }, body });
  });
  const page = await context.newPage();
  await page.goto(ORIGIN + '/');
  return { context, page, blocked };
}

// The VPS rewrite keeps the length for these streams, so a patched file can be served for <video> without remuxing.
function patchedFile(path: string) {
  const m = readMp4(path);
  const out = Buffer.from(m.file);
  const at = (u: Uint8Array) => u.byteOffset - m.file.byteOffset;
  const fixedConfig = rewriteHevcDescription(m.hvcC);
  if (fixedConfig.length !== m.hvcC.length) throw new Error('length changed');
  out.set(fixedConfig, at(m.hvcC));
  for (const s of m.samples) { const d = rewriteHevcSample(s.data, 4); if (d.length !== s.data.length) throw new Error('length changed'); if (d !== s.data) out.set(d, at(s.data)); }
  return out;
}

async function videoElement(browser: Browser, path: string, label: string, patched: boolean) {
  const files = new Map([['/clip.mp4', patched ? patchedFile(path) : readMp4(path).file]]);
  const { context, page, blocked } = await open(browser, files);
  const log: unknown[] = [];
  const cdp = await context.newCDPSession(page);
  for (const event of ['Media.playerMessagesLogged', 'Media.playerErrorsRaised', 'Media.playerEventsAdded', 'Media.playerPropertiesChanged'] as const) {
    cdp.on(event, (e: any) => log.push({ event: event.slice(6), ...e, playerId: undefined }));
  }
  await cdp.send('Media.enable');
  const result = await page.evaluate(async () => {
    const v = document.createElement('video'); v.muted = true; document.body.append(v);
    let played = 0;
    const done = new Promise<string>((resolve) => {
      v.onerror = () => resolve(`error ${v.error?.code}: ${v.error?.message}`);
      const tick = () => { played++; if (played >= 60) resolve('played'); else v.requestVideoFrameCallback(tick); };
      v.requestVideoFrameCallback(tick);
      setTimeout(() => resolve('timeout'), 20000);
    });
    v.src = '/clip.mp4'; v.play().catch(() => {});
    const outcome = await done; const t = v.currentTime; const w = `${v.videoWidth}x${v.videoHeight}`;
    v.pause(); v.removeAttribute('src'); v.load();
    return { outcome, presentedFrames: played, currentTime: t, size: w };
  });
  await new Promise((r) => setTimeout(r, 500));
  await context.close();
  return { label, patched, result, blocked, log };
}

const [mode, ...rest] = process.argv.slice(2);
const clips = rest;
const out: any = { mode, results: [] };
if (mode === 'webcodecs' || mode === 'webkit') {
  const browser = mode === 'webkit' ? await webkit.launch({ headless: true }) : await chromium.launch({ channel: 'chrome', headless: true, args: ARGS });
  out.version = browser.version();
  for (const clip of clips) {
    const { m, list, facts } = variants(clip, 240);
    const files = new Map(list.map((v, i) => [`/v${i}`, pack(v)]));
    const { context, page, blocked } = await open(browser, files);
    out.userAgent ??= await page.evaluate(() => navigator.userAgent);
    const results: any[] = [];
    for (let i = 0; i < list.length; i++) {
      if (mode === 'webkit' && !['original', 'VPS extension cleared in description and in-band'].includes(list[i].name)) continue;
      results.push({ variant: list[i].name, ...(await decode(page, `/v${i}`, m.width, m.height)) });
    }
    out.results.push({ clip: `${m.width}x${m.height}`, facts, results, blocked });
    await context.close();
  }
  await browser.close();
} else if (mode === 'video') {
  const browser = await chromium.launch({ channel: 'chrome', headless: true, args: ARGS });
  out.version = browser.version();
  for (const clip of clips) for (const patched of [false, true]) out.results.push(await videoElement(browser, clip, `${readMp4(clip).width}x${readMp4(clip).height}`, patched));
  await browser.close();
} else if (mode === 'stderr') {
  const browser = await chromium.launch({ channel: 'chrome', headless: true, args: [...ARGS, '--enable-logging=stderr', '--v=1', '--vmodule=*h265*=4,*video_toolbox*=4'] });
  out.version = browser.version();
  const { m, list } = variants(clips[0], 1);
  const { context, page } = await open(browser, new Map([['/v0', pack(list[0])]]));
  out.results.push(await decode(page, '/v0', m.width, m.height));
  await context.close(); await browser.close();
}
console.log(JSON.stringify(out, null, 1));
