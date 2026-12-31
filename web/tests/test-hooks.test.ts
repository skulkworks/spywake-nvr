import { afterEach, describe, expect, it, vi } from 'vitest';
import { diagnosticsOn, testHook, testShared, testSwitch } from '../src/test-hooks';
import {
  computedGlobalsIn, computedGlobalWrites, EXPECTED_PROBES, namesUsed, NOT_PROBES, probeNames, probesOutsideHelper, sources,
  SPEC_OWN, specSources, unguardedCallsIn, unguardedHelperCalls, unnamedHelperCalls, withoutComments, withoutStrings,
} from './probe-scan';

type Page = Record<string, unknown>;

describe('the test hooks helper (in the test build)', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it('puts a probe on the window and takes it off, unless a newer one has taken its place', () => {
    const page: Page = {};
    vi.stubGlobal('window', page);
    const first = () => 1;
    const offFirst = testHook('swSample', first);
    expect(page.swSample).toBe(first);
    const second = () => 2;
    const offSecond = testHook('swSample', second);
    offFirst();
    expect(page.swSample).toBe(second);
    offSecond();
    expect('swSample' in page).toBe(false);
  });

  it('reads a switch set before the page loaded, and nothing when none was', () => {
    vi.stubGlobal('window', { swTestOverlayIdleMs: 1_000 });
    expect(testSwitch('swTestOverlayIdleMs')).toBe(1_000);
    expect(testSwitch('swOther')).toBeUndefined();
  });

  it('keeps a shared object on the window across screens', () => {
    const page: Page = {};
    vi.stubGlobal('window', page);
    const kept = testShared('swCounters', () => ({ made: 0 }));
    kept.made++;
    expect(testShared('swCounters', () => ({ made: 0 }))).toBe(kept);
    expect(page.swCounters).toEqual({ made: 1 });
  });

  it('has the diagnostics switch on only when the page set it to true', () => {
    vi.stubGlobal('window', { swDiagnostics: true });
    expect(diagnosticsOn()).toBe(true);
    vi.stubGlobal('window', { swDiagnostics: 'yes' });
    expect(diagnosticsOn()).toBe(false);
    vi.stubGlobal('window', {});
    expect(diagnosticsOn()).toBe(false);
  });
});

describe('the probes in the sources', () => {
  it('names every probe only through the helper: no `sw…` property on anything any other way', () => {
    expect(probesOutsideHelper()).toEqual([]);
  });

  it('names every probe in quotes in its helper call', () => {
    expect(unnamedHelperCalls()).toEqual([]);
  });

  it('guards every helper call with the build flag, call by call', () => {
    expect(unguardedHelperCalls()).toEqual([]);
  });

  it('uses no computed name on window or globalThis', () => {
    expect(computedGlobalWrites()).toEqual([]);
  });

  it('hands the helper exactly the listed probes', () => {
    expect([...probeNames()].sort()).toEqual([...EXPECTED_PROBES].sort());
  });

  it('has the specs use only listed probes, their own names and the history keys', () => {
    const allowed = new Set([...EXPECTED_PROBES, ...SPEC_OWN, ...NOT_PROBES]);
    const unlisted: string[] = [];
    for (const { file, code } of specSources()) {
      for (const name of namesUsed(code)) if (!allowed.has(name)) unlisted.push(`${file} ${name}`);
    }
    expect(unlisted).toEqual([]);
  });

  it('never uses the specs’ own names in the app', () => {
    const own = new Set(SPEC_OWN);
    const used = sources().flatMap(({ file, code }) => [...namesUsed(code)].filter((name) => own.has(name)).map((name) => `${file} ${name}`));
    expect(used).toEqual([]);
  });
});

describe('the scan itself', () => {
  it('reads code without its comments, keeping an address in a string', () => {
    expect(withoutComments("a(); // window.swX\nconst u = 'https://h/x'; /* swY */ <!-- swZ -->")).toBe("a(); \nconst u = 'https://h/x';  ");
  });

  it('blanks strings to the same length', () => {
    expect(withoutStrings("a('{;}', \"x\", `y${1}`)")).toBe("a('   ', \" \", `     `)");
  });

  it('finds a probe used as a property, a key, a quoted bracket or an `in`, and not a string that merely starts with sw', () => {
    expect([...namesUsed("window.swA = 1; const t: Window & { swB?: number } = w; w['swC']; 'swD' in w; f({ swE: 1 })")].sort())
      .toEqual(['swA', 'swB', 'swC', 'swD', 'swE']);
    expect([...namesUsed("const label = 'swExample'; el.className = \"swThing\"; log(`swOther here`);")]).toEqual([]);
  });

  it('accepts each guard the app uses', () => {
    const code = [
      "if (__SW_TEST_HOOKS__) testHook('swA', a);",
      "if (__SW_TEST_HOOKS__ && diagnosticsOn()) events.own({ dispose: testHook('swB', () => made.stats) });",
      "if (__SW_TEST_HOOKS__) $effect(() => {\n  if (!diagnosticsOn()) return;\n  return testHook('swC', () => ({ a: 1 }));\n});",
      "const unhook = __SW_TEST_HOOKS__ ? [\n  testHook('swD', () => 1),\n  testHook('swE', (id: string) => grid.probe(id)),\n] : [];",
      "const idle = __SW_TEST_HOOKS__ ? overlayIdleMs(testSwitch('swF')) : OVERLAY_IDLE_MS;",
      "const off = __SW_TEST_HOOKS__ && measurement ? testHook('swG', () => x) : null;",
      "if (typeof window !== 'undefined') {\n  watch();\n  if (__SW_TEST_HOOKS__) testHook('swH', census);\n}",
      "if (__SW_TEST_HOOKS__) onMount(() => {\n  const unhook = [testHook('swI', () => drawn), testHook('swJ', (id: string) => {\n    const c = q(`canvas[x=\"${id}\"]`);\n    return c;\n  })];\n  return () => { for (const off of unhook) off(); };\n});",
    ].join('\n');
    expect(unguardedCallsIn(code)).toEqual([]);
  });

  it('refuses a call in a guarded file that is not itself guarded', () => {
    const code = [
      "if (__SW_TEST_HOOKS__) testHook('swA', a);",
      "testHook('swB', b);",
      "if (__SW_TEST_HOOKS__) { first(); }\ntestHook('swC', c);",
      "if (__SW_TEST_HOOKS__) first(); else testHook('swD', d);",
      "const x = __SW_TEST_HOOKS__ ? null : testHook('swE', e);",
      "if (!__SW_TEST_HOOKS__) testSwitch('swF');",
      "$effect(() => { if (!diagnosticsOn()) return; });",
    ].join('\n');
    expect(unguardedCallsIn(code)).toEqual(['2 testHook', '4 testHook', '5 testHook', '6 testHook', '7 testSwitch', '8 diagnosticsOn']);
  });

  it('refuses a computed name on the global, and allows a quoted one and a field named window', () => {
    expect(computedGlobalsIn("globalThis['sw' + location.hash.slice(1)] = 1;")).toHaveLength(1);
    expect(computedGlobalsIn('(window as unknown as Record<string, unknown>)[name] = v;')).toHaveLength(1);
    expect(computedGlobalsIn('Object.assign(window, { [key]: v });')).toHaveLength(1);
    expect(computedGlobalsIn("Reflect.set(globalThis, key, v);")).toHaveLength(1);
    expect(computedGlobalsIn("window['swX'] = 1; slot.window[kind]++; window.addEventListener('x', f);")).toEqual([]);
  });
});
