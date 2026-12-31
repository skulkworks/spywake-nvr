// Builds the page into the one file the server puts beside the copies (open-a-backup.html, which is committed so that
// building the server needs no Node). Run `pnpm install && pnpm build` here after changing open.html, open.js or parts.js.
// `--check` only says whether the committed file is what they make.
import { build } from 'esbuild';
import { readFileSync, readdirSync, realpathSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

const here = import.meta.dirname;
const made = await build({
  entryPoints: [join(here, 'open.js')], bundle: true, minify: true, target: 'es2023', format: 'iife', write: false, metafile: true,
  charset: 'ascii', legalComments: 'none',
});
const script = made.outputFiles[0].text.trim().replaceAll('</script', '<\\/script').replaceAll('<!--', '<\\!--');

/** The packages inside, each with its licence, as those licences ask. */
const folders = new Set(Object.keys(made.metafile.inputs)
  .filter((file) => file.includes('node_modules'))
  .map((file) => {
    let at = dirname(realpathSync(file));
    for (;;) {
      try {
        if (JSON.parse(readFileSync(join(at, 'package.json'), 'utf8')).version) return at;
      } catch { /* further up */ }
      at = dirname(at);
    }
  }));
const notices = [...folders].map((folder) => {
  const { name, version, license } = JSON.parse(readFileSync(join(folder, 'package.json'), 'utf8'));
  if (!['MIT', 'BSD-3-Clause', 'Apache-2.0', 'ISC'].includes(license)) throw new Error(`${name}: ${license}`);
  const file = readdirSync(folder).find((each) => /^licen[cs]e/i.test(each));
  return `${name} ${version} (${license})\n\n${readFileSync(join(folder, file), 'utf8').trim()}`;
}).sort().join('\n\n---\n\n').replaceAll('--', '- -');

const page = readFileSync(join(here, 'open.html'), 'utf8')
  .replace('/*SCRIPT*/', () => script)
  .replace('NOTICES', () => notices);
const out = join(here, 'open-a-backup.html');
if (process.argv.includes('--check')) {
  if (readFileSync(out, 'utf8') !== page) throw new Error('open-a-backup.html is out of date: run pnpm build');
} else {
  writeFileSync(out, page);
}
console.log(`${Math.round(page.length / 1024)} KB, ${folders.size} packages inside`);
