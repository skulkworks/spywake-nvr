import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { TIMELINE_SIZES } from '../src/ui/timeline/sizes';
import {
  readTrackTokens,
  TRACK_COLOUR_TOKENS,
  TRACK_FONT_TOKENS,
  TRACK_MOTION_TOKENS,
  TRACK_SIZE_TOKENS,
} from '../src/ui/timeline/track-tokens';

const css = readFileSync(new URL('../src/ui/tokens.css', import.meta.url), 'utf8');

/** Custom properties declared inside the first block whose selector matches. */
function block(selector: string): Map<string, string> {
  const at = css.indexOf(selector + ' {');
  if (at < 0) throw new Error(`no ${selector} block in tokens.css`);
  const body = css.slice(css.indexOf('{', at) + 1, css.indexOf('}', at));
  const out = new Map<string, string>();
  for (const m of body.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)) out.set(m[1], m[2].trim());
  return out;
}

const root = block(':root');

describe('track tokens in tokens.css', () => {
  it('declares every token the track reads on :root', () => {
    const names = [
      ...Object.values(TRACK_COLOUR_TOKENS),
      ...Object.values(TRACK_SIZE_TOKENS),
      ...Object.values(TRACK_FONT_TOKENS),
    ];
    expect(names.filter((n) => !root.has(n))).toEqual([]);
  });

  const sizeNames = [
    '--sw-track-well',
    '--sw-track-hit',
    '--sw-mark-h',
    '--sw-mark-min-w',
    '--sw-event-hit',
    '--sw-cluster-min-w',
  ] as const;

  it.each([
    { selector: '[data-pointer="mouse"]', pointer: 'mouse' as const },
    { selector: '[data-pointer="touch"]', pointer: 'touch' as const },
  ])('$selector agrees with the model sizes for $pointer', ({ selector, pointer }) => {
    const b = block(selector);
    for (const name of sizeNames) expect(b.get(name), name).toBe(`${TIMELINE_SIZES[pointer][name]}px`);
    expect(b.get('--sw-playhead-knob')).toBe(`${TIMELINE_SIZES[pointer].playheadKnob}px`);
  });

  it('keeps the touch media query in step with the touch block', () => {
    const at = css.indexOf('@media (pointer: coarse)');
    const body = css.slice(css.indexOf('{', css.indexOf(':root', at)) + 1, css.indexOf('}', at));
    const touch = block('[data-pointer="touch"]');
    for (const m of body.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)) expect(touch.get(m[1]), m[1]).toBe(m[2].trim());
  });

  it('gives the mouse head, well and labels that add up to the row', () => {
    const t = readTrackTokens((n) => root.get(n) ?? '');
    expect(t.sizes.head + t.sizes.well + t.sizes.labels).toBe(t.sizes.hit);
    expect(t.sizes).toMatchObject({ head: 16, well: 36, labels: 20, hit: 72, knob: 12, edge: 3, playheadWidth: 2 });
    expect(t.colours.live).toBe('#3FB37F');
    expect(t.colours.coverage).toBe('rgba(255, 255, 255, 0.10)');
  });
});

describe('readTrackTokens', () => {
  const values = new Map(root);

  it.each([
    { name: '--sw-track-well', value: '', error: 'needs the design token --sw-track-well' },
    { name: '--sw-track-well', value: '3rem', error: 'must be in px' },
    { name: '--sw-live', value: '   ', error: 'needs the design token --sw-live' },
  ])('refuses $name = "$value"', ({ name, value, error }) => {
    const get = (n: string) => (n === name ? value : values.get(n) ?? '');
    expect(() => readTrackTokens(get)).toThrow(error);
  });

  it.each([
    { raw: ' 52px ', expected: 52 },
    { raw: '10.5px', expected: 10.5 },
  ])('reads "$raw" as $expected', ({ raw, expected }) => {
    const get = (n: string) => (n === '--sw-track-well' ? raw : values.get(n) ?? '');
    expect(readTrackTokens(get).sizes.well).toBe(expected);
  });
});

describe('the knob while pressed and snapped', () => {
  it.each([
    { selector: '[data-pointer="mouse"]', rest: '12px', pressed: '14px', snapped: '16px' },
    { selector: '[data-pointer="touch"]', rest: '16px', pressed: '18px', snapped: '20px' },
  ])('grows by 2 px pressed and 4 px snapped in $selector, as the prototype does', ({ selector, rest, pressed, snapped }) => {
    const b = block(selector);
    expect([b.get('--sw-playhead-knob'), b.get('--sw-playhead-knob-pressed'), b.get('--sw-playhead-knob-snapped')]).toEqual([rest, pressed, snapped]);
  });

  it('reads them as track sizes', () => {
    const t = readTrackTokens((n) => root.get(n) ?? '');
    expect([t.sizes.knob, t.sizes.knobPressed, t.sizes.knobSnapped]).toEqual([12, 14, 16]);
  });
});

describe('mark, bracket and pulse tokens', () => {
  it('declares every motion token on :root and zeroes --sw-t-pulse under reduced motion', () => {
    const names = Object.values(TRACK_MOTION_TOKENS);
    expect(names.filter((n) => !root.has(n))).toEqual([]);
    const t = readTrackTokens((n) => root.get(n) ?? '');
    expect(t.motion.pulseMs).toBe(1400);
    expect(t.sizes).toMatchObject({
      markHeight: 24,
      markMinWidth: 8,
      markRadius: 3,
      markGrow: 3,
      markStripe: 3,
      markPulseWidth: 2,
      clusterMinWidth: 24,
      motionHeight: 3,
      bracketWidth: 2,
      bracketHeight: 5,
    });
    expect(t.colours).toMatchObject({
      person: '#FF7400',
      vehicle: '#4F86C6',
      animal: '#3FA9A4',
      accent: '#FF7400',
      clusterInk: '#100F18',
      markPulse: '#FFFFFF',
    });

    const at = css.indexOf('@media (prefers-reduced-motion: reduce)');
    const body = css.slice(css.indexOf('{', css.indexOf(':root', at)) + 1, css.indexOf('}', at));
    const reduced = new Map([...body.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
    expect(reduced.get('--sw-t-pulse')).toBe('0ms');
  });

  it('parses seconds and refuses bad motion units', () => {
    const values = new Map(root);
    expect(readTrackTokens((n) => (n === '--sw-t-pulse' ? '1.5s' : values.get(n) ?? '')).motion.pulseMs).toBe(1500);
    expect(() => readTrackTokens((n) => (n === '--sw-t-pulse' ? '14px' : values.get(n) ?? ''))).toThrow('must be in ms or s');
  });
});
