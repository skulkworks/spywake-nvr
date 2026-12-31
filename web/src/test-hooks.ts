// The browser specs' probes on `window` (`swGridPictures`, `swCameraTimeline` and the rest) and the switches they set
// before the page loads (`swDiagnostics`, `swTestOverlayIdleMs`). They exist only in the test build: Vite sets
// `__SW_TEST_HOOKS__` from the build mode (see `vite.config.ts`), false in `vite build --mode release`, which is the
// build the server ships. Every probe goes through this module, and every use of it sits under an
// `if (__SW_TEST_HOOKS__)` (or `__SW_TEST_HOOKS__ &&`) in the file that uses it, so the shipped build drops the probe,
// its name and the code only it uses. `tests/test-hooks.test.ts` checks both: no `window.sw…` outside this module,
// and no probe name in the shipped bundle. A test that bundles `src/` itself (the playback driver, the HEVC proof tool)
// must build with `vite.config.ts` too (`tests/e2e/driver-build.ts`): with `configFile: false` the flag is undefined, and
// the code stops at its first use of it.

/** A probe's or switch's name on `window`. */
export type ProbeName = `sw${string}`;

const page = (): Record<string, unknown> => window as unknown as Record<string, unknown>;

/**
 * Puts `value` on the window as `name` for the specs. Returns what takes it off again, only while it is still this
 * value, so an older screen's cleanup never removes a newer one's probe.
 */
export function testHook(name: ProbeName, value: unknown): () => void {
  if (!__SW_TEST_HOOKS__) return () => {};
  const host = page();
  host[name] = value;
  return () => { if (host[name] === value) delete host[name]; };
}

/** A switch a spec set on the window before the page loaded; `undefined` when none was (and always in the shipped build). */
export function testSwitch(name: ProbeName): unknown {
  if (!__SW_TEST_HOOKS__ || typeof window === 'undefined') return undefined;
  return page()[name];
}

/** An object kept on the window across screens as `name`, made by `make` the first time. */
export function testShared<T extends object>(name: ProbeName, make: () => T): T {
  if (!__SW_TEST_HOOKS__) return make();
  const host = page();
  return (host[name] ??= make()) as T;
}

/**
 * Whether the page was opened with the diagnostics switch on (`window.swDiagnostics = true` before the app loads, as
 * the browser specs do with Playwright's addInitScript). An ordinary page never has it, so the probes that ask for it
 * are not put on the window there even in the test build; the shipped build has neither.
 */
export function diagnosticsOn(): boolean {
  return __SW_TEST_HOOKS__ && testSwitch('swDiagnostics') === true;
}
