// The shipped build (`vite build --mode release`, as `pnpm build:release` makes it) has none of the specs' probes on
// `window` and none of the code only the tests and the benchmark use: built here into a temporary folder (a few
// seconds), and the test build beside it, which must have them all, so a check that finds nothing has been shown to
// find them. A `dist-release` already built is checked too, as it is what a server built now would embed.
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { brotliDecompressSync } from 'node:zlib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { EXPECTED_PROBES, filesUnder, namesInBundle, NOT_PROBES, TEST_ONLY_CODE, testOnlyCodeIn, webRoot } from './probe-scan';

const vite = join(webRoot, 'node_modules/vite/bin/vite.js');
const scratch = mkdtempSync(join(tmpdir(), 'sw-release-bundle-'));

function build(mode: string | null): string {
  const outDir = join(scratch, mode ?? 'test');
  const result = spawnSync(process.execPath, [vite, 'build', ...(mode ? ['--mode', mode] : []), '--outDir', outDir, '--emptyOutDir', '--logLevel', 'error'], {
    cwd: webRoot, encoding: 'utf8',
  });
  if (result.status !== 0) throw new Error(`vite build ${mode ?? ''} failed:\n${result.stdout}\n${result.stderr}`);
  return outDir;
}

/** The probe names in a bundle, other than the history keys, with the file each is in. */
const probesIn = (dir: string) => [...namesInBundle(dir)].filter(([name]) => !NOT_PROBES.has(name)).map(([name, file]) => `${name} in ${file}`);
/** The test-only code a bundle has, with the file each is in. */
const testCodeIn = (dir: string) => [...testOnlyCodeIn(dir)].map(([what, file]) => `${what} (${file})`);
/** The brand files a bundle has (brand/, linked from index.html or drawn beside the name), by their name in brand/. */
const BRAND = /^assets\/(favicon|favicon-16|favicon-24|favicon-32|icon-192|icon-512|apple-touch-icon|Spywake-Color)-[\w-]{8}\.(ico|png|svg)$/;
/** The sample pictures a bundle has as files, by scene name, and how its scripts refer to them. */
function samplesIn(dir: string) {
  const files = filesUnder(dir);
  const pictures = files.filter((file) => /\.(svg|webp)$/.test(file) && !BRAND.test(file)).sort();
  const scripts = files.filter((file) => file.endsWith('.js')).map((file) => readFileSync(join(dir, file), 'utf8')).join('\n');
  return {
    scenes: pictures.map((file) => file.replace(/^assets\/(.+)-[\w-]{8}\.\w+$/, '$1')),
    fingerprinted: pictures.every((file) => /^assets\/[\w-]+-[\w-]{8}\.\w+$/.test(file)),
    /** Each file is named in the scripts by its path on this server, never inlined as a data URL. */
    referenced: pictures.every((file) => ['"', "'", '`'].some((quote) => scripts.includes(`${quote}/${file}${quote}`))),
    inlined: /data:image\/(svg|webp)/.test(scripts),
  };
}

describe('the shipped build', () => {
  let release = '';
  let test = '';
  beforeAll(() => {
    release = build('release');
    test = build(null);
  }, 120_000);
  afterAll(() => { rmSync(scratch, { recursive: true, force: true }); });

  it('has every listed probe in the test build, so the check can find them', () => {
    const found = namesInBundle(test);
    expect(EXPECTED_PROBES.filter((name) => !found.has(name))).toEqual([]);
  });

  it('has no probe, no switch and no `sw…` property but the history keys', () => {
    expect(probesIn(release)).toEqual([]);
  });

  it('has the test-only code in the test build, so the check can find it', () => {
    expect(TEST_ONLY_CODE.map(({ what }) => what).filter((what) => !testOnlyCodeIn(test).has(what))).toEqual([]);
  });

  it('has none of the worker’s probe, measurement or census code, no ?measure= and no lab', () => {
    expect(testCodeIn(release)).toEqual([]);
    expect(filesUnder(release).filter((file) => /Lab-/.test(file))).toEqual([]);
  });

  it('has the two driveway pictures of Viewing’s example as fingerprinted files on this server, and none of the other sample pictures', () => {
    expect(samplesIn(release)).toEqual({ scenes: ['drive-person', 'drive-wind'], fingerprinted: true, referenced: true, inlined: false });
  });

  it('has the brand icons as fingerprinted files under /assets/, the seven that index.html links and the ship beside the name', () => {
    const brand = filesUnder(release).filter((file) => BRAND.test(file)).map((file) => file.replace(BRAND, '$1.$2')).sort();
    expect(brand).toEqual(['Spywake-Color.svg', 'apple-touch-icon.png', 'favicon-16.png', 'favicon-24.png', 'favicon-32.png', 'favicon.ico', 'icon-192.png', 'icon-512.png']);
    const html = readFileSync(join(release, 'index.html'), 'utf8');
    const links = [...html.matchAll(/<link rel="(?:icon|apple-touch-icon)"[^>]* href="([^"]+)"/g)].map((match) => match[1]);
    expect(links.length).toBe(7);
    expect(links.filter((href) => !/^\/assets\/[\w-]+-[\w-]{8}\.(ico|png)$/.test(href))).toEqual([]);
  });

  it('has a brotli copy of the document, every script and every stylesheet, each the same as its file', () => {
    const files = filesUnder(release);
    const text = files.filter((file) => /\.(html|js|css)$/.test(file));
    expect(text.length).toBeGreaterThan(3);
    for (const file of text) expect(brotliDecompressSync(readFileSync(join(release, `${file}.br`))).equals(readFileSync(join(release, file))), file).toBe(true);
    expect(files.filter((file) => /\.(png|ico|webp)\.br$/.test(file))).toEqual([]);
  });

  it('links a fingerprinted web app manifest under /assets/ with Home Screen icons and dark theme tokens', () => {
    const html = readFileSync(join(release, 'index.html'), 'utf8');
    expect(html).toContain('viewport-fit=cover');
    expect(html).toContain('<meta name="apple-mobile-web-app-capable" content="yes"');
    expect(html).toContain('<meta name="mobile-web-app-capable" content="yes"');
    expect(html).toContain('<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent"');
    expect(html).toContain('<meta name="theme-color" content="#16181C"');
    const match = /<link rel="manifest" href="(\/assets\/manifest-[\w-]{8}\.webmanifest)"/.exec(html);
    expect(match).not.toBeNull();
    const manifestPath = match![1].slice(1);
    const files = new Set(filesUnder(release));
    expect(files.has(manifestPath)).toBe(true);
    const manifest = JSON.parse(readFileSync(join(release, manifestPath), 'utf8'));
    expect(manifest).toMatchObject({
      name: 'Spywake',
      short_name: 'Spywake',
      start_url: '/',
      scope: '/',
      display: 'standalone',
      background_color: '#0B0C0E',
      theme_color: '#16181C',
    });
    expect(manifest.icons).toHaveLength(2);
    for (const icon of manifest.icons as { src: string; sizes: string; type: string }[]) {
      expect(icon.type).toBe('image/png');
      expect(icon.src).toMatch(/^\/assets\/icon-(192|512)-[\w-]{8}\.png$/);
      expect(files.has(icon.src.slice(1))).toBe(true);
    }
  });

  it.runIf(existsSync(join(webRoot, 'dist-release/index.html')))('has none in dist-release, as built', () => {
    const dir = join(webRoot, 'dist-release');
    expect(probesIn(dir)).toEqual([]);
    expect(testCodeIn(dir)).toEqual([]);
  });
});
