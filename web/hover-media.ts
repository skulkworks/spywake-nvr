// A finger's tap leaves `:hover` on what it tapped until the next tap, so a phone would keep a button lit. This puts the
// `:hover` part of every rule under `@media (hover: hover)`, which only a pointer that can hover matches, and leaves the
// rest of the rule where it was. A component can then write `:is(:hover, :focus-visible)` and be right on both.
//
// It refuses what it can't split, with the way to write it instead: a phone would quietly lose the keyboard's half.

/** What this uses of PostCSS's rule (Vite brings PostCSS along, and it is not a dependency of its own). */
type Container = { type: string; name?: string; params?: string; parent?: Container };
type Rule = Container & {
  selectors: string[]; nodes: { type: string }[]; error(message: string): Error;
  clone(changes?: { selectors: string[] }): Rule; before(node: unknown): void; replaceWith(node: unknown): void;
};
type AtRuleMaker = new (options: { name: string; params: string; nodes: unknown[] }) => unknown;

const QUERY = '(hover: hover)';
const HOVER = /:hover(?![\w-])/;

/**
 * A selector without its hovered case: `.a:is(:hover, :focus-visible)` is `.a:is(:focus-visible)`, `.a:hover` is nothing.
 * A list in brackets loses the choices that ask for `:hover`, however they are written (Svelte writes its class into them).
 */
export function withoutHover(selector: string): string | null {
  if (!HOVER.test(selector)) return selector;
  const choices = [''];
  let rest = '';
  let depth = 0;
  for (const character of selector) {
    if (character === ')' && --depth === 0) {
      if (/:not\($/.test(rest) && HOVER.test(choices.join())) throw new Error('write what the hovered control looks like, not :not(:hover)');
      const kept = choices.map((choice) => withoutHover(choice.trim())).filter((choice) => choice !== null);
      if (!kept.length) return null;
      rest += kept.join(', ');
    }
    if (depth === 0) rest += character;
    else if (character === ',' && depth === 1) choices.push('');
    else choices[choices.length - 1] += character;
    if (character === '(' && ++depth === 1) choices.splice(0, choices.length, '');
  }
  return HOVER.test(rest) ? null : rest;
}

const covered = (rule: Container): boolean => {
  for (let at = rule.parent; at; at = at.parent) if (at.type === 'atrule' && at.name === 'media' && /\(\s*hover\s*[:)]/.test(at.params ?? '')) return true;
  return false;
};

/** The PostCSS plugin. */
export function hoverMedia() {
  return {
    postcssPlugin: 'sw-hover-media',
    Rule(rule: Rule, { AtRule }: { AtRule: AtRuleMaker }) {
      if (!rule.selectors.some((selector) => HOVER.test(selector)) || covered(rule)) return;
      if (rule.nodes.some((node) => node.type !== 'decl' && node.type !== 'comment')) throw rule.error('no rules nested in one with :hover: write them out');
      let without: string[];
      try { without = rule.selectors.map(withoutHover).filter((selector) => selector !== null); }
      catch (error) { throw rule.error((error as Error).message); }
      const hovered = rule.selectors.filter((selector) => HOVER.test(selector));
      if (without.length) rule.before(rule.clone({ selectors: without }));
      rule.replaceWith(new AtRule({ name: 'media', params: QUERY, nodes: [rule.clone({ selectors: hovered })] }));
    },
  };
}
