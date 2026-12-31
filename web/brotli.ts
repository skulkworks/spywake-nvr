import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { brotliCompress, constants } from 'node:zlib';
import type { Plugin } from 'vite';

const compress = promisify(brotliCompress);

/** Writes `<file>.br` beside each text file of the build that it makes smaller: sw-serve embeds and sends it to browsers that take it. */
export function brotliCopies(): Plugin {
  return {
    name: 'sw-brotli',
    apply: 'build',
    async writeBundle({ dir }, bundle) {
      await Promise.all(Object.keys(bundle).filter((name) => /\.(js|css|svg|html|webmanifest|json)$/.test(name)).map(async (name) => {
        const file = join(dir!, name);
        const source = readFileSync(file);
        const copy = await compress(source, { params: { [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY, [constants.BROTLI_PARAM_SIZE_HINT]: source.length } });
        if (copy.length < source.length) writeFileSync(`${file}.br`, copy);
      }));
    },
  };
}
