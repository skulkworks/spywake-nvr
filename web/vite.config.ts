import { svelte } from '@sveltejs/vite-plugin-svelte';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';
import { apiSchemas } from './api-schemas.ts';
import { brotliCopies } from './brotli.ts';
import { hoverMedia } from './hover-media.ts';

// `release` is the shipped build (`pnpm build:release`, into `dist-release`): it has none of the specs' probes on
// `window` (src/test-hooks.ts), and brotli copies for the server to send. Every other mode, `pnpm build` and the unit
// tests included, has the probes and no copies.
export const RELEASE_MODE = 'release';

/**
 * Emits a fingerprinted `manifest.webmanifest` under `/assets/` pointing at the emitted 192 and 512 px brand icons,
 * and rewrites `<link rel="manifest">` in `index.html` to that exact path (sw-serve serves only `/` and `/assets/`).
 */
function webManifestPlugin(): Plugin {
  let manifestFile = '';
  return {
    name: 'sw-web-manifest',
    // Not for a library build: the browser specs' driver has no page.
    apply: (config, { command }) => command === 'build' && !config.build?.lib,
    generateBundle(_options, bundle) {
      const names = Object.keys(bundle);
      const icon192 = names.find((name) => /^assets\/icon-192-[\w-]+\.png$/.test(name));
      const icon512 = names.find((name) => /^assets\/icon-512-[\w-]+\.png$/.test(name));
      if (!icon192 || !icon512) throw new Error('sw-web-manifest: emitted 192 and 512 px brand icons not found');
      const manifest = JSON.stringify({
        name: 'Spywake',
        short_name: 'Spywake',
        start_url: '/',
        scope: '/',
        display: 'standalone',
        background_color: '#0B0C0E',
        theme_color: '#16181C',
        icons: [
          { src: `/${icon192}`, sizes: '192x192', type: 'image/png' },
          { src: `/${icon512}`, sizes: '512x512', type: 'image/png' },
        ],
      }, null, 2) + '\n';
      const ref = this.emitFile({ type: 'asset', name: 'manifest.webmanifest', source: manifest });
      manifestFile = this.getFileName(ref);
      const index = bundle['index.html'];
      if (index && index.type === 'asset' && typeof index.source === 'string') {
        index.source = index.source.replace('href="/assets/manifest.webmanifest"', `href="/${manifestFile}"`);
      }
    },
    transformIndexHtml: {
      order: 'post',
      handler(html) {
        return manifestFile ? html.replace('href="/assets/manifest.webmanifest"', `href="/${manifestFile}"`) : html;
      },
    },
  };
}

export default defineConfig(({ mode }) => ({
  plugins: [svelte(), apiSchemas(), webManifestPlugin(), mode === RELEASE_MODE && brotliCopies()],
  // Every browser the application runs in knows modulepreload.
  build: { modulePreload: { polyfill: false } },
  css: { postcss: { plugins: [hoverMedia()] } },
  define: { __SW_TEST_HOOKS__: JSON.stringify(mode !== RELEASE_MODE) },
  worker: { plugins: () => [apiSchemas(), ...(mode === 'avc-baseline' ? [{
    name: 'benchmark-avc-baseline',
    enforce: 'pre' as const,
    transform(_source: string, id: string) {
      if (id.endsWith('/sw/avc-sps.ts')) return [
        'export const prepareAvcDescription = description => ({ description, inOrder: false });',
        'export const rewriteAvcSample = data => data;',
      ].join('\n');
    },
  }] : [])] },
  test: { include: ['tests/**/*.test.ts'] },
}));
