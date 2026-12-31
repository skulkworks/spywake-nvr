import { expect, type Page } from '@playwright/test';

/** What Tab reached: its words, how clearly its focused look differs from its look at rest, and what is wrong with it. */
export type Reached = { readonly name: string; readonly step: number; readonly changed: readonly string[]; readonly wrong: readonly string[] };

/**
 * The smallest difference that counts as one a person can find: a contrast of 1.2 between the control at rest and
 * focused, in its background, words, border or fill (WCAG's ratio; the smallest step between two of the client's greys
 * that shows on a laptop's screen). A line under words, or a control that grows by a tenth, counts as more.
 */
export const LEAST_STEP = 1.2;

/** The least contrast of words on a control that is focused (WCAG AA for text of these sizes), whatever they are at rest. */
const LEAST_WORDS = 4.5;

/** Safari's Tab skips links and buttons unless Option is held, and WebKit's does here. */
const tabKey = (page: Page) => page.context().browser()!.browserType().name() === 'webkit' ? 'Alt+Tab' : 'Tab';

/** Measures the control with the focus, focused and then at rest, and gives the focus back. Null when it was seen already. */
function measure(leastWords: number): Reached | null {
  type Colour = [number, number, number, number];
  type Look = { box: CSSStyleDeclaration; behind: Colour };
  const page = window as Window & { __focusSeen?: WeakSet<Element> };
  const seen = (page.__focusSeen ??= new WeakSet());
  const control = document.activeElement as HTMLElement | null;
  if (!control || control === document.body || seen.has(control)) return null;
  seen.add(control);

  const parse = (text: string): Colour[] => [...text.matchAll(/(rgba?|color)\(([^)]*)\)/g)].map((match) => {
    const parts = match[2].replace('srgb', '').split(/[\s,/]+/).filter(Boolean).map(Number);
    const scale = match[1] === 'color' ? 255 : 1;
    return [parts[0] * scale, parts[1] * scale, parts[2] * scale, parts[3] ?? 1];
  });
  const over = (below: Colour, above: Colour): Colour => {
    const mix = (at: 0 | 1 | 2) => below[at] * (1 - above[3]) + above[at] * above[3];
    return [mix(0), mix(1), mix(2), 1];
  };
  const light = (colour: Colour) => {
    const [r, g, b] = colour.slice(0, 3).map((value) => { const v = value / 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a: Colour, b: Colour) => { const [low, high] = [light(a), light(b)].sort((x, y) => x - y); return (high + 0.05) / (low + 0.05); };
  const drawing = (style: CSSStyleDeclaration) => style.backgroundRepeat.includes('no-repeat') && /^\d/.test(style.backgroundSize) && !style.backgroundSize.startsWith('100%');
  /** A hairline drawn as a shadow inside the edge. */
  const hairline = (shadow: string) => /0px 0px 0px (1|1\.5|2)px inset/.test(shadow);
  /** What an element paints behind its words: its colour, an even gradient over it, and an inset shadow that fills it. */
  const layers = (style: CSSStyleDeclaration): Colour[] => {
    // The topmost gradient, unless it is a small drawing in a corner (a pop-up's chevron) and not laid over the box.
    const image = style.backgroundImage.startsWith('linear-gradient') && !drawing(style) ? parse(style.backgroundImage.split(/, (?=[a-z-]+-gradient\()/)[0]) : [];
    const fill = /\binset\b/.test(style.boxShadow) && /\s\d{3,}(\.\d+)?px/.test(style.boxShadow) ? parse(style.boxShadow) : [];
    return [...parse(style.backgroundColor), ...image.slice(-1), ...fill.slice(0, 1)];
  };
  const behind = (element: Element): Colour => {
    const chain: Element[] = [];
    for (let at: Element | null = element; at; at = at.parentElement) chain.unshift(at);
    return chain.flatMap((each) => layers(getComputedStyle(each))).reduce(over, [0, 0, 0, 1]);
  };

  // The control, what is drawn in it, and the row or label it is drawn as.
  const parts: [Element, string][] = [];
  const add = (element: Element) => { for (const pseudo of ['', '::before', '::after']) parts.push([element, pseudo]); };
  add(control);
  for (const each of [...control.querySelectorAll('*')].slice(0, 40)) add(each);
  if (control.parentElement) add(control.parentElement);
  const label = control.closest('label');
  if (label && label !== control.parentElement) add(label);

  const KEYS = ['backgroundColor', 'backgroundImage', 'color', 'borderTopColor', 'boxShadow', 'textDecorationLine', 'textDecorationThickness',
    'filter', 'scale', 'accentColor', 'fill', 'stroke', 'strokeWidth', 'r', 'display', 'opacity'] as const;
  const read = () => parts.map(([element, pseudo]) => {
    const style = getComputedStyle(element, pseudo || undefined);
    const values = Object.fromEntries(KEYS.map((key) => [key, style.getPropertyValue(key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`))])) as Record<(typeof KEYS)[number], string>;
    const at = pseudo && element ? layers(style).reduce(over, behind(element)) : behind(element);
    return { values, behind: at, drawn: !pseudo || style.content !== 'none', outline: style.outlineStyle === 'none' || parseFloat(style.outlineWidth) === 0 ? '' : style.outline };
  });

  const wrong: string[] = [];
  const focused = read();
  if (!control.matches(':focus-visible')) wrong.push('the page doesn’t call it focused by the keyboard');
  // The box's own outline and its label's: a grid tile's outline for something seen on its camera is a child, and stays.
  focused.forEach((each, index) => { if (each.outline && (parts[index][0] === control || parts[index][0] === label)) wrong.push(`an outline: ${each.outline}`); });
  /** The words drawn on the control, or on the label it sits in, and how they stand out from what is behind them. */
  const words = (state: string) => {
    for (const element of [...new Set([control, ...control.querySelectorAll('*'), ...(label ? [label, ...label.querySelectorAll('*')] : [])])]) {
      const text = [...element.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.textContent?.trim()).join('');
      const style = getComputedStyle(element);
      if (!text || element.closest('svg, [aria-hidden="true"], option') || element.getClientRects().length === 0 || style.clipPath !== 'none') continue;
      const at = behind(element);
      const ratio = contrast(at, over(at, parse(style.color)[0]));
      if (ratio < leastWords) wrong.push(`${state}, “${text.slice(0, 30)}” has a contrast of ${ratio.toFixed(2)}`);
    }
    // An empty field's words are its placeholder's.
    if (control instanceof HTMLInputElement && control.placeholder && !control.value) {
      const style = getComputedStyle(control, '::placeholder');
      const [r, g, b, alpha] = parse(style.color)[0];
      const at = behind(control);
      const ratio = contrast(at, over(at, [r, g, b, alpha * Number(style.opacity)]));
      if (ratio < leastWords) wrong.push(`${state}, the placeholder “${control.placeholder.slice(0, 30)}” has a contrast of ${ratio.toFixed(2)}`);
    }
  };
  const own = () => { const style = getComputedStyle(control); return { shadow: style.boxShadow, border: parseFloat(style.borderTopWidth), radius: style.borderRadius, image: style.backgroundImage.replace(/rgba?\([^)]*\)/g, ''), drawn: drawing(style) }; };
  const box = own();
  words('focused');
  control.blur();
  const rest = read();
  const was = own();
  if (hairline(was.shadow) && !hairline(box.shadow) && box.border === 0) wrong.push('it loses its hairline');
  if (was.drawn && was.image !== box.image) wrong.push('it loses what its background draws');
  if (was.radius !== box.radius) wrong.push(`its corners change from ${was.radius} to ${box.radius}`);
  if (control.matches('.danger, .nf-danger')) words('at rest');
  control.focus({ preventScroll: true });

  let step = 1;
  const changed: string[] = [];
  const orange = (text: string) => parse(text).some(([r, g, b]) => r > 230 && g > 90 && g < 160 && b < 80);
  focused.forEach((now, index) => {
    const before = rest[index];
    if (!now.drawn && !before.drawn) return;
    const near = parts[index][0] === control || parts[index][0].contains(control) || control.contains(parts[index][0]);
    if (!near) return;
    for (const key of KEYS) {
      if (now.values[key] === before.values[key]) continue;
      changed.push(`${parts[index][1] || parts[index][0].localName} ${key}`);
      const [a] = parse(before.values[key]), [b] = parse(now.values[key]);
      if (key === 'color' || key === 'borderTopColor' || key === 'fill' || key === 'stroke' || key === 'accentColor') {
        if (a && b) step = Math.max(step, contrast(over(before.behind, a), over(now.behind, b)));
        else step = Math.max(step, 2);
      } else if (key === 'textDecorationLine' || key === 'textDecorationThickness' || key === 'r' || key === 'display') step = Math.max(step, 2);
      else if (key === 'scale') { if (Math.abs((parseFloat(now.values.scale) || 1) - (parseFloat(before.values.scale) || 1)) >= 0.1) step = Math.max(step, 1.5); }
      else if (key === 'filter') step = Math.max(step, 1.3);
      if ((key === 'boxShadow' || key === 'borderTopColor') && orange(now.values[key]) && !orange(before.values[key])) wrong.push(`an orange ${key}`);
    }
    step = Math.max(step, contrast(before.behind, now.behind));
    // A gradient that isn't even (a tile's name bar) is judged by its darker end.
    const [bar, lit] = [parse(before.values.backgroundImage), parse(now.values.backgroundImage)].map((stops) => stops.at(-1));
    if (bar && lit && now.values.backgroundImage !== before.values.backgroundImage) step = Math.max(step, contrast(over([0, 0, 0, 1], bar), over([0, 0, 0, 1], lit)));
  });
  const said = control.getAttribute('aria-label') ?? (control as HTMLInputElement).labels?.[0]?.textContent ?? control.textContent ?? '';
  const name = `${control.localName}${control.getAttribute('type') ? `[${control.getAttribute('type')}]` : ''}.${[...control.classList].filter((each) => !each.startsWith('svelte-')).join('.')} “${said.trim().replace(/\s+/g, ' ').slice(0, 50)}”`;
  // A list whose rows take no focus of their own shows the keyboard's place on the row it names.
  const row = control.getAttribute('aria-activedescendant');
  if (row && document.getElementById(row)) return { name, step: 21, changed: ['its row'], wrong };
  if (changed.length === 0) wrong.push(control.matches('input[type=range]') ? 'slider' : 'it looks as it does at rest');
  return { name, step: Math.round(step * 100) / 100, changed: [...new Set(changed)], wrong };
}

/**
 * Tabs from where the focus is until it comes round, or `most` times, and checks every control reached: it looks
 * different from how it looks at rest, by at least LEAST_STEP, draws no outline and no orange line, keeps its own
 * hairline, corners and chevron, and has words of at least LEAST_WORDS. Returns them.
 */
export async function tabThrough(page: Page, where: string, { most = 80, least = 1 } = {}): Promise<Reached[]> {
  const key = tabKey(page);
  const reached: Reached[] = [];
  let outside = 0;
  for (let press = 0; press < most && outside < 2; press++) {
    await page.keyboard.press(key);
    const one = await focusedLook(page);
    if (one) reached.push(one);
    // Out of the page and back in at the top, once, and then it has come round.
    else outside++;
  }
  expectFound(reached, where);
  expect(reached.length, `${where}: controls reached`).toBeGreaterThanOrEqual(least);
  return reached;
}

/** The same check on the control that has the focus now: a menu's items, reached with the arrow keys. */
export async function focusedNow(page: Page, where: string): Promise<Reached | null> {
  const one = await focusedLook(page);
  if (one) expectFound([one], where);
  return one;
}

/**
 * `measure`, and for a slider the pixels: a page can't read the style of a slider's track and thumb, so its box is
 * photographed (in memory only) with the focus and without.
 */
async function focusedLook(page: Page): Promise<Reached | null> {
  const one = await page.evaluate(measure, LEAST_WORDS);
  if (!one?.wrong.includes('slider')) return one;
  const slider = page.locator('input[type=range]:focus');
  const focused = await slider.screenshot({ animations: 'disabled' });
  const element = await slider.elementHandle();
  await element!.evaluate((input) => (input as HTMLElement).blur());
  const rest = await element!.screenshot({ animations: 'disabled' });
  await element!.evaluate((input) => (input as HTMLElement).focus());
  const same = focused.equals(rest);
  return { ...one, step: same ? 1 : 1.5, changed: ['its picture'], wrong: one.wrong.filter((each) => each !== 'slider').concat(same ? ['it looks as it does at rest'] : []) };
}

function expectFound(reached: readonly Reached[], where: string) {
  if (process.env.SW_FOCUS_LOG) for (const each of reached) console.log(`${where}\t${each.step}\t${each.name}\t${each.changed.slice(0, 4).join(', ')}\t${each.wrong.join('; ')}`);
  const bad = reached.filter((each) => each.wrong.length || each.step < LEAST_STEP)
    .map((each) => `${each.name}: ${each.wrong.join('; ') || `a step of ${each.step}`} (${each.changed.join(', ')})`);
  expect.soft(bad, where).toEqual([]);
}
