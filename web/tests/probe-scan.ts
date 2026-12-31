// Reads the web client's sources, its browser specs and its built bundles for the specs' probes on `window`. Used by
// `test-hooks.test.ts` and `release-bundle.test.ts`.
//
// What counts as a use of a probe name (`sw` and a capital) is a use that can reach an object's property: `.swX`, a
// key `swX:` or `swX?:` (an object or a type, `Window & { swX?: … }`), a bracket with the name in quotes
// (`['swX']`), `'swX' in …`, and a call to the helper with it. A string that merely starts with `sw` (a label, a
// class name, `'swExample'` as text) is none of these, so it never trips the scan.
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';

export const webRoot = join(import.meta.dirname, '..');
const srcRoot = join(webRoot, 'src');

/** The module every probe goes through. */
export const HELPER = 'test-hooks.ts';

/**
 * Every probe and switch the browser specs (and the grid benchmark) use on `window`, written out here rather than
 * read from the sources: a probe deleted from the app, or a new one added without being listed, fails these tests.
 */
export const EXPECTED_PROBES: readonly string[] = [
  'swBoxLab', 'swBoxLabProbe', 'swCameraPicture', 'swCameraProbe', 'swCameraTimeline', 'swCameraTimelineCounters',
  'swCameraZoom', 'swDiagnostics', 'swEventSnapshot', 'swEventsBrowser', 'swGridActivity', 'swGridPictures', 'swGridProbe', 'swGridReadout', 'swGridSteps', 'swHearing',
  'swMeasureLive', 'swMediaCensus', 'swMediaTestLate', 'swOverview', 'swRecordedPaints', 'swTestLate', 'swTestOverlayIdleMs',
  'swTestFailKeys', 'swTestRefuseCodecs', 'swThumbs', 'swTrackLab',
];

/**
 * Names the specs put on `window` themselves, from their own init scripts, for their own bookkeeping (a log of what a
 * listener saw, a marker that the page did not reload). The app never reads or writes them.
 */
export const SPEC_OWN: readonly string[] = [
  'swAdded', 'swCardLog', 'swFades', 'swKeyWhileTap', 'swLastPointer', 'swLower', 'swMenus', 'swMoves', 'swNotes',
  'swPanelLog', 'swPanelTiming', 'swPlaybackLog', 'swPointerId', 'swRec', 'swRunning', 'swSaid', 'swSameDocument',
  'swSamePage', 'swScreenLog', 'swTag', 'swTagged', 'swTestGone', 'swTypes',
];

/**
 * `sw…` names that are not probes on `window` and so may appear anywhere, the shipped bundle included: keys in a
 * history entry's own state (`history.state`), written and read by the app itself.
 */
export const NOT_PROBES = new Set(['swPrevious', 'swEventsPlace']);

const NAME = String.raw`sw[A-Z][A-Za-z0-9]*`;
/** The uses of a name that can reach a property (see the top of this file), each capturing the name. */
const PROPERTY_USES = [
  new RegExp(String.raw`\.\s*(${NAME})\b`, 'g'),
  new RegExp(String.raw`(?:^|[{,;(\s])(${NAME})\s*\??\s*:(?!:)`, 'gm'),
  new RegExp(String.raw`\[\s*['"\`](${NAME})['"\`]\s*\]`, 'g'),
  new RegExp(String.raw`['"\`](${NAME})['"\`]\s+in\b`, 'g'),
];
/** A call to the helper: `testHook(`, `testSwitch(`, `testShared(` or `diagnosticsOn(`. */
const HELPER_CALL = /\b(testHook|testSwitch|testShared|diagnosticsOn)\s*\(/g;
/** A helper call whose first argument is a probe's name in quotes. */
const NAMED_CALL = new RegExp(String.raw`\btest(?:Hook|Switch|Shared)\(\s*['"](${NAME})['"]`, 'g');

/** Every file under `dir`, as paths relative to it. */
export function filesUnder(dir: string): string[] {
  return readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => relative(dir, join(entry.parentPath, entry.name)));
}

/** The source without its comments (block, line and HTML), so a comment naming a probe is not a use of it. */
export function withoutComments(source: string): string {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/<!--[\s\S]*?-->/g, '')
    // A line comment, but not the `//` of an address in a string.
    .replace(/(^|[^:'"`\\])\/\/.*$/gm, '$1');
}

/** The code with every string's contents blanked to spaces (same length), so braces and semicolons in strings don't count. */
export function withoutStrings(code: string): string {
  return code.replace(/'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`/g, (string) => string[0] + ' '.repeat(string.length - 2) + string[0]);
}

/** The web client's source files (TypeScript and Svelte), relative to `src/`, with their code (comments removed). */
export function sources(): { file: string; code: string }[] {
  return filesUnder(srcRoot)
    .filter((file) => /\.(ts|svelte)$/.test(file))
    .map((file) => ({ file, code: withoutComments(readFileSync(join(srcRoot, file), 'utf8')) }));
}

/** The browser specs and their helpers, and the Playwright configurations, with their code. */
export function specSources(): { file: string; code: string }[] {
  const e2e = join(webRoot, 'tests/e2e');
  const specs = filesUnder(e2e).filter((file) => file.endsWith('.ts')).map((file) => ({ file: `tests/e2e/${file}`, path: join(e2e, file) }));
  const configs = readdirSync(webRoot).filter((file) => /^playwright.*\.ts$/.test(file)).map((file) => ({ file, path: join(webRoot, file) }));
  return [...specs, ...configs].map(({ file, path }) => ({ file, code: withoutComments(readFileSync(path, 'utf8')) }));
}

const lineOf = (code: string, index: number) => code.slice(0, index).split('\n').length;

/** Each use of a name in `code` that can reach a property (see the top of this file). */
export function propertyUses(code: string): { name: string; index: number }[] {
  const found: { name: string; index: number }[] = [];
  for (const pattern of PROPERTY_USES) for (const match of code.matchAll(pattern)) found.push({ name: match[1], index: match.index });
  return found;
}

/** Every `sw…` name a piece of code uses as a property, or hands to the helper. */
export function namesUsed(code: string): Set<string> {
  const names = new Set(propertyUses(code).map(({ name }) => name));
  for (const match of code.matchAll(NAMED_CALL)) names.add(match[1]);
  return names;
}

/** Every probe and switch name the sources hand to the helper, and the helper's own (`swDiagnostics`). */
export function probeNames(): Set<string> {
  const names = new Set<string>();
  for (const { code } of sources()) for (const match of code.matchAll(NAMED_CALL)) names.add(match[1]);
  return names;
}

/** Each probe name used as a property outside the helper, other than `NOT_PROBES`: `file:line name`. */
export function probesOutsideHelper(): string[] {
  const found: string[] = [];
  for (const { file, code } of sources()) {
    if (file === HELPER) continue;
    for (const { name, index } of propertyUses(code)) if (!NOT_PROBES.has(name)) found.push(`${file}:${lineOf(code, index)} ${name}`);
  }
  return found;
}

/** Each helper call outside the helper whose name is not a probe's name in quotes (`testHook(name, …)`). */
export function unnamedHelperCalls(): string[] {
  const found: string[] = [];
  for (const { file, code } of sources()) {
    if (file === HELPER) continue;
    for (const match of code.matchAll(HELPER_CALL)) {
      if (match[1] === 'diagnosticsOn') continue;
      const rest = code.slice(match.index + match[0].length);
      if (!new RegExp(String.raw`^\s*['"]${NAME}['"]`).test(rest)) found.push(`${file}:${lineOf(code, match.index)} ${match[1]}`);
    }
  }
  return found;
}

/**
 * Whether a statement's text before a call guards it with the build flag: `if (__SW_TEST_HOOKS__` (alone or first in
 * an `&&`), or `__SW_TEST_HOOKS__ ?` with the call in the ternary's first branch, or `__SW_TEST_HOOKS__ &&`.
 */
function guards(prefix: string): boolean {
  if (/(?:^|[^\w$])if\s*\(\s*__SW_TEST_HOOKS__\s*(?:\)|&&)/.test(prefix)) return true;
  for (const match of prefix.matchAll(/(?<![!\w$.])__SW_TEST_HOOKS__\s*(\?|&&)/g)) {
    if (match[1] === '&&') return true;
    // A ternary: guarded only if no `:` at the same depth comes after the `?` (the call is not in the other branch).
    let depth = 0;
    let other = false;
    for (const c of prefix.slice(match.index + match[0].length)) {
      if ('([{'.includes(c)) depth++;
      else if (')]}'.includes(c)) depth--;
      else if (c === ':' && depth === 0) other = true;
    }
    if (!other) return true;
  }
  return false;
}

/**
 * Whether the call starting at `index` sits under the build flag. Walks back from the call: the text of the
 * statement it is in, then of each statement around it (out through every bracket and block that holds it), and asks
 * whether any of them guards it. A `;` or a closed block on the way ends a statement, so a guard on a statement
 * before it, or on an `if` whose `else` holds the call, does not count.
 */
export function guarded(code: string, index: number): boolean {
  const text = withoutStrings(code);
  let depth = 0;
  let collecting = true;
  let prefix = '';
  for (let i = index - 1; i >= 0; i--) {
    const c = text[i];
    if (')]}'.includes(c)) {
      if (depth === 0 && c === '}' && collecting) {
        // A block or object closed before the call at this level: the statement starts after it.
        if (guards(prefix)) return true;
        collecting = false;
      }
      depth++;
      if (collecting) prefix = c + prefix;
      continue;
    }
    if ('([{'.includes(c)) {
      if (depth > 0) {
        depth--;
        if (collecting) prefix = c + prefix;
        continue;
      }
      // Out through a bracket or block that holds the call: the statement around it goes on before it.
      if (collecting && guards(prefix)) return true;
      collecting = true;
      prefix = '';
      continue;
    }
    if (c === ';' && depth === 0) {
      if (collecting && guards(prefix)) return true;
      collecting = false;
      continue;
    }
    if (collecting) prefix = c + prefix;
  }
  return collecting && guards(prefix);
}

/** Each helper call in `code` that is not under the build flag: `line call`. */
export function unguardedCallsIn(code: string): string[] {
  const found: string[] = [];
  for (const match of code.matchAll(HELPER_CALL)) {
    // A declaration or a method of the same name is not a call to the helper.
    if (/(?:function|\.)\s*$/.test(code.slice(Math.max(0, match.index - 12), match.index))) continue;
    if (!guarded(code, match.index)) found.push(`${lineOf(code, match.index)} ${match[1]}`);
  }
  return found;
}

/** Each helper call outside the helper that is not under the build flag: `file:line call`. */
export function unguardedHelperCalls(): string[] {
  return sources().filter(({ file }) => file !== HELPER).flatMap(({ file, code }) => unguardedCallsIn(code).map((call) => `${file}:${call}`));
}

/**
 * Each write or read of `window`, `globalThis` or `self` through a bracket with anything but a name in quotes
 * (`window[name]`, `(globalThis as any)['sw' + x]`), or through `Object.assign`, `Object.defineProperty` or
 * `Reflect.set` on them, outside the helper: a probe whose name the scan cannot read.
 */
export function computedGlobalWrites(): string[] {
  return sources().filter(({ file }) => file !== HELPER).flatMap(({ file, code }) => computedGlobalsIn(code).map((use) => `${file}:${use}`));
}

const GLOBAL = String.raw`(?<![\w$.])(?:window|globalThis|self)`;
const COMPUTED_GLOBAL = [
  // A bracket on the global, perhaps through a cast in parentheses: `window[x]`, `(window as any)[x]`.
  new RegExp(String.raw`${GLOBAL}\s*(?:as\s+[^;()]*?\))?\s*\)?\s*!?\s*\[`, 'g'),
  new RegExp(String.raw`\b(?:Object\.(?:assign|defineProperty|defineProperties)|Reflect\.(?:set|defineProperty))\s*\(\s*\(?\s*${GLOBAL}\b`, 'g'),
];

/** Each computed use of the global in `code` (see `computedGlobalWrites`): `line text`. */
export function computedGlobalsIn(code: string): string[] {
  const found: string[] = [];
  for (const pattern of COMPUTED_GLOBAL) {
    for (const match of code.matchAll(pattern)) {
      const end = match.index + match[0].length;
      // A name in quotes in the bracket is a literal property: the name scan reads it.
      if (match[0].endsWith('[') && /^\s*(['"])sw[A-Za-z0-9]*\1\s*\]/.test(code.slice(end))) continue;
      if (match[0].endsWith('[') && /^\s*(['"])[^'"]*\1\s*\]/.test(code.slice(end))) continue;
      found.push(`${lineOf(code, match.index)} ${match[0].trim()}`);
    }
  }
  return found;
}

/** Every `sw…` name a built bundle's files under `dir` (JavaScript and HTML) use as a property or name exactly. */
export function namesInBundle(dir: string, exact: readonly string[] = EXPECTED_PROBES): Map<string, string> {
  const found = new Map<string, string>();
  for (const file of filesUnder(dir).filter((name) => /\.(js|mjs|html)$/.test(name))) {
    const text = readFileSync(join(dir, file), 'utf8');
    for (const name of namesUsed(text)) if (!found.has(name)) found.set(name, file);
    for (const name of exact) if (!found.has(name) && new RegExp(String.raw`\b${name}\b`).test(text)) found.set(name, file);
    if (text.includes('__SW_TEST_HOOKS__')) found.set('__SW_TEST_HOOKS__', file);
  }
  return found;
}

/**
 * What only the test build's code has (the media worker's probe, measurement and census, the benchmark's `?measure=`
 * option and its per-frame marks, and the labs), each a pattern its bundle must match and the shipped one must not.
 */
export const TEST_ONLY_CODE: readonly { what: string; files: RegExp; pattern: RegExp }[] = [
  { what: 'the worker answers probes', files: /media-worker/, pattern: /===\s*[`'"]probe[`'"]/ },
  { what: 'the worker answers measurements', files: /media-worker/, pattern: /type\s*:\s*[`'"]measurement[`'"]/ },
  { what: 'the worker sends its census', files: /media-worker/, pattern: /type\s*:\s*[`'"]census[`'"]/ },
  { what: 'the worker counts its decoders', files: /media-worker/, pattern: /\bdecoders\s*:/ },
  { what: 'the worker marks frames for the benchmark', files: /media-worker/, pattern: /sw-draw/ },
  { what: 'the worker reads a measurement switch', files: /media-worker/, pattern: /\bmeasurement\b/ },
  { what: 'the page reads ?measure=', files: /./, pattern: /\.get\(\s*[`'"]measure[`'"]\s*\)/ },
  { what: 'the timeline lab', files: /./, pattern: /timeline-lab|TrackLab-/ },
  { what: 'the box lab', files: /./, pattern: /boxes-lab|BoxLab-/ },
  // Settings → Viewing's drawn example: what it drew, for the specs.
  { what: 'the Viewing example says what it drew', files: /./, pattern: /data-(drawn|labels|faint)\b/ },
  // And whether its sample picture was painted or failed to load.
  { what: 'the Viewing example says whether its picture was painted', files: /./, pattern: /data-example-picture\b/ },
  // And which picture it drew: a camera's snapshot by its ID, or the illustration.
  { what: 'the Viewing example says which picture it drew', files: /./, pattern: /data-example-source\b/ },
  // The zones and masks editor's drawing state, for the specs only.
  { what: 'the outline editor’s test attributes', files: /./, pattern: /data-(?:points|closed|crossing|area-id)\b/ },
  // The recorded lane's paint log, for the parked replay spec: its storage and both methods.
  { what: 'the worker logs each paint', files: /media-worker/, pattern: /\blogPaint\b/ },
  { what: 'the worker hands its paints over', files: /media-worker/, pattern: /\btakePaints\b/ },
  { what: 'the worker keeps its paints', files: /media-worker/, pattern: /\bpaints\s*[:=]/ },
];

/** Which of `TEST_ONLY_CODE` the built bundle under `dir` has, by `what`, with the file. */
export function testOnlyCodeIn(dir: string): Map<string, string> {
  const found = new Map<string, string>();
  const files = filesUnder(join(dir, 'assets')).filter((name) => name.endsWith('.js'));
  for (const { what, files: wanted, pattern } of TEST_ONLY_CODE) {
    for (const file of files.filter((name) => wanted.test(name))) {
      if (pattern.test(readFileSync(join(dir, 'assets', file), 'utf8')) || pattern.test(file)) { found.set(what, file); break; }
    }
  }
  return found;
}
