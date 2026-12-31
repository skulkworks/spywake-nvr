import { join } from 'node:path';
import { build } from 'vite';
import { root } from './fixture';

const web = join(root, 'web');
let built: Promise<string> | undefined;

/**
 * `driver.ts` as one script for `page.evaluate`, built once per run. It is built with the project's own Vite config, as
 * `pnpm build` builds the application, so it gets the same `define`s: the playback code it bundles reads
 * `__SW_TEST_HOOKS__`, which only that config sets, and without it the engine stops at its first picture.
 */
export function buildDriver(): Promise<string> {
  built ??= (async () => {
    const builds = await build({ root: web, configFile: join(web, 'vite.config.ts'), logLevel: 'warn',
      build: { write: false, lib: { entry: join(web, 'tests/e2e/driver.ts'), name: 'FixturePlayback', formats: ['iife'] } } });
    const output = Array.isArray(builds) ? builds[0] : builds;
    const entry = 'output' in output ? output.output.find((chunk) => chunk.type === 'chunk' && chunk.isEntry) : undefined;
    if (entry?.type !== 'chunk') throw new Error('The playback observer did not build.');
    return entry.code;
  })();
  return built;
}
