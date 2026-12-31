import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { preprocessCSS, resolveConfig } from 'vite';
import { describe, expect, it } from 'vitest';
import { hoverMedia, withoutHover } from '../hover-media';

// Nothing in the web client draws a focus ring: a control with the
// keyboard's focus looks as it does under the pointer. The shared rules are in src/ui/base.css. These read every
// stylesheet and every component's styles, so neither a ring nor a control the keyboard can't find comes back; what the
// controls look like on a page is tests/e2e/focus-*.spec.ts.

const srcRoot = join(import.meta.dirname, '../src');

type Rule = { file: string; at: readonly string[]; selector: string; declarations: readonly (readonly [string, string])[] };

/** The rules in a stylesheet, each with the at-rules around it. */
function rulesOf(css: string, file: string): Rule[] {
  const rules: Rule[] = [];
  const open: string[] = [];
  let text = '';
  for (const character of css.replace(/\/\*[\s\S]*?\*\//g, '')) {
    if (character === '{') { open.push(text.trim().replace(/\s+/g, ' ')); text = ''; }
    else if (character === '}') {
      const selector = open.pop() ?? '';
      if (!selector.startsWith('@') && !open.some((each) => /^@(-webkit-)?keyframes/.test(each))) {
        const declarations = text.split(';').map((each) => each.trim()).filter(Boolean)
          .map((each) => [each.slice(0, each.indexOf(':')).trim(), each.slice(each.indexOf(':') + 1).trim()] as const);
        rules.push({ file, at: open.filter((each) => each.startsWith('@')), selector, declarations });
      }
      text = '';
    } else text += character;
  }
  return rules;
}

function sheets(): { file: string; css: string }[] {
  return readdirSync(srcRoot, { recursive: true, encoding: 'utf8' }).filter((name) => /\.(css|svelte)$/.test(name)).map((name) => {
    const text = readFileSync(join(srcRoot, name), 'utf8');
    const css = name.endsWith('.css') ? text : [...text.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((match) => match[1]).join('\n');
    return { file: relative(srcRoot, join(srcRoot, name)), css };
  });
}

const FOCUS = /:focus(?:-visible|-within)?(?![\w-])/;
const HOVER = /:hover(?![\w-])/;
const highContrast = (rule: Rule) => rule.at.some((each) => /forced-colors:\s*active/.test(each));
/** The accent by any of its names. `--sw-accent-ink` is the dark text on it, and the hovered fills are not lines. */
const ACCENT = /--sw-(accent(?!-ink)|person|ev-new-wash)|#ff7400|255,\s*116,\s*0|\borange\b/i;

/** What in a rule for a focused control draws a ring. */
function rings(rule: Rule): string[] {
  if (!FOCUS.test(rule.selector) || highContrast(rule)) return [];
  return rule.declarations.filter(([name, value]) => {
    if (/^outline(-style|-width|-color)?$/.test(name)) return !/^(none|0(px)?)( !important)?$/.test(value);
    if (name === 'box-shadow' || /^(border|stroke)(?!.*(radius|width|style))/.test(name)) return ACCENT.test(value);
    return false;
  }).map(([name, value]) => `${rule.file}: ${rule.selector} { ${name}: ${value} }`);
}

const LOOKS = /^(background|color|border|box-shadow|text-decoration|filter|fill|stroke|scale)/;
const normal = (selector: string) => selector.replace(/\s+/g, ' ').trim();
/** A selector list's parts, the commas inside brackets left alone. */
function parts(selector: string): string[] {
  const list = [''];
  let depth = 0;
  for (const character of selector) {
    if (character === '(') depth++;
    if (character === ')') depth--;
    if (character === ',' && depth === 0) list.push('');
    else list[list.length - 1] += character;
  }
  return list.map(normal);
}

/** The rules that change a control's look under the pointer and leave out the keyboard's focus. */
function hoverAlone(rules: readonly Rule[]): string[] {
  const focused = new Set(rules.flatMap((rule) => parts(rule.selector)).filter((part) => FOCUS.test(part)).map((part) => part.replace(FOCUS, ':hover')));
  return rules.filter((rule) => rule.declarations.some(([name]) => LOOKS.test(name)))
    .flatMap((rule) => parts(rule.selector).filter((part) => HOVER.test(part) && !FOCUS.test(part) && !focused.has(part)).map((part) => `${rule.file}: ${part}`));
}

/** What a selector is about, without its states: `.seg button:not(:disabled):hover` is `.seg button`. */
function bare(selector: string): string {
  let text = selector;
  for (let before = ''; before !== text;) { before = text; text = text.replace(/:(?:is|not|where|has)\([^()]*\)|:[\w-]+(?![\w(-])/g, ''); }
  return normal(text);
}

/** The rules that light up a control which has a look of its own for when it can't be pressed, and don't leave that out. */
function litDisabled(rules: readonly Rule[]): string[] {
  const offRules = rules.filter((rule) => /:disabled/.test(rule.selector));
  const off = new Map<string, boolean>();
  for (const rule of offRules) for (const part of parts(rule.selector)) {
    if (!/:disabled/.test(part.replace(/:not\([^()]*\)/g, ''))) continue;
    off.set(bare(part), off.get(bare(part)) || rule.declarations.some(([name, value]) => name === 'pointer-events' && value === 'none'));
  }
  return rules.filter((rule) => rule.declarations.some(([name]) => LOOKS.test(name)))
    .flatMap((rule) => parts(rule.selector).filter((part) => HOVER.test(part) && off.get(bare(part)) === false && !/:not\([^()]*:disabled|:enabled/.test(part))
      .map((part) => `${rule.file}: ${part}`));
}

describe('the look of the keyboard’s focus', () => {
  const all = sheets().map(({ file, css }) => rulesOf(css, file));

  it('reads the components: there are rules for focused controls to check', () => {
    expect(all.flat().filter((rule) => FOCUS.test(rule.selector)).length).toBeGreaterThan(40);
  });

  it('has no ring in any stylesheet or component', () => {
    expect(all.flat().flatMap(rings)).toEqual([]);
  });

  it('gives the focused control whatever the hovered one gets', () => {
    expect(all.flatMap(hoverAlone)).toEqual([]);
  });

  it('leaves a control that can’t be pressed as it is under the pointer', () => {
    expect(all.flatMap(litDisabled)).toEqual([]);
    const lit = (css: string) => litDisabled(rulesOf(css, 'x'));
    expect(lit('.a b:is(:hover, :focus-visible) { color: red; } .a b:disabled { opacity: 0.4; }')).toEqual(['x: .a b:is(:hover, :focus-visible)']);
    expect(lit('.a:not(:disabled):is(:hover, :focus-visible) { color: red; } .a:disabled { opacity: 0.4; }')).toEqual([]);
    expect(lit('.a:is(:hover, :focus-visible) { color: red; } .a:disabled { pointer-events: none; }')).toEqual([]);
  });

  it('keeps the system’s outline in Windows’ high contrast mode, in one place', () => {
    const outlines = all.flat().filter((rule) => highContrast(rule) && rule.declarations.some(([name]) => name === 'outline'));
    expect(outlines.map((rule) => rule.file)).toEqual(['ui/base.css']);
  });

  it('would find a ring, however it is drawn, and a hovered look the keyboard doesn’t get', () => {
    const found = (css: string) => rulesOf(css, 'x').flatMap(rings).length;
    expect(found('.a:focus-visible { outline: 2px solid var(--sw-text); }')).toBe(1);
    expect(found('@media (pointer: fine) { .a:focus { outline-color: red; } }')).toBe(1);
    expect(found('.a:focus-within { box-shadow: 0 0 0 2px var(--sw-accent); }')).toBe(1);
    expect(found('.a:has(input:focus-visible) { border-color: #FF7400; }')).toBe(1);
    expect(found('.a:is(:hover, :focus-visible) { box-shadow: inset 0 0 0 1px rgba(255, 116, 0, 0.5); }')).toBe(1);
    expect(found('.a:focus { outline: none; background: var(--sw-accent-hover); } .b { outline: 2px solid red; }')).toBe(0);
    expect(found('@media (forced-colors: active) { .a:focus-visible { outline: 2px solid Highlight; } }')).toBe(0);
    const alone = (css: string) => hoverAlone(rulesOf(css, 'x'));
    expect(alone('.a:hover { background: red; }')).toEqual(['x: .a:hover']);
    expect(alone('.a:hover, .a:focus-visible { background: red; } .b:is(:hover, :focus-visible) { color: red; } .c:hover { opacity: 1; }')).toEqual([]);
  });
});

describe('the hovered look and a finger', () => {
  it('leaves the rest of a selector when its hovered case is taken out', () => {
    expect(withoutHover('.a:is(:hover, :focus-visible)')).toBe('.a:is(:focus-visible)');
    expect(withoutHover('.a:is(:focus-visible, :hover)::before')).toBe('.a:is(:focus-visible)::before');
    expect(withoutHover('.a:has(input:is(:hover, :focus-visible)) b')).toBe('.a:has(input:is(:focus-visible)) b');
    expect(withoutHover('.a:is(.b:hover, :focus-visible)')).toBe('.a:is(:focus-visible)');
    expect(withoutHover('.a:where(:focus-visible, :hover:not(:disabled), .c)')).toBe('.a:where(:focus-visible, .c)');
    expect(withoutHover('.a:has(b:hover, input:focus-visible)')).toBe('.a:has(input:focus-visible)');
    expect(withoutHover('.a:is(:where(.s):hover, :where(.s):focus-visible)')).toBe('.a:is(:where(.s):focus-visible)');
    expect(withoutHover('.a:hover')).toBeNull();
    expect(withoutHover('.a:has(b:hover)')).toBeNull();
    expect(withoutHover('.a:is(.b, .c):hover .d')).toBeNull();
    expect(withoutHover('.a:not(:disabled):hover .b')).toBeNull();
    expect(withoutHover('.a')).toBe('.a');
  });

  it('puts the hovered case of every rule under a pointer that can hover, in the build’s own configuration', async () => {
    const config = await resolveConfig({ root: join(import.meta.dirname, '..'), logLevel: 'silent' }, 'build');
    expect(JSON.stringify((config.css.postcss as { plugins: unknown[] }).plugins)).toBe(JSON.stringify([hoverMedia()]));
    const { code } = await preprocessCSS('.a:is(:hover, :focus-visible), .b { color: red } .c:hover { top: 0 } @media (hover: hover) { .d:hover { top: 0 } }', join(srcRoot, 'x.css'), config);
    const rules = rulesOf(code, 'x').map((rule) => [rule.at.join(' '), rule.selector]);
    expect(rules).toEqual([
      ['', '.a:is(:focus-visible), .b'], ['@media (hover: hover)', '.a:is(:hover, :focus-visible)'],
      ['@media (hover: hover)', '.c:hover'], ['@media (hover: hover)', '.d:hover'],
    ]);
  });

  it('refuses what it can’t split, and says how to write it', async () => {
    const config = await resolveConfig({ root: join(import.meta.dirname, '..'), logLevel: 'silent' }, 'build');
    const build = (css: string) => preprocessCSS(css, join(srcRoot, 'x.css'), config);
    await expect(build('.a:not(:hover) { color: red }')).rejects.toThrow('not :not(:hover)');
    await expect(build('.a:not(.b, :hover) { color: red }')).rejects.toThrow('not :not(:hover)');
    await expect(build('.a:is(:hover, :focus-visible) { color: red; & b { top: 0 } }')).rejects.toThrow('no rules nested');
  });
});
