// The rounded letters of camera text come from a font file of our own (29 December 2026: Rounded looked like Standard).
import { existsSync, readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { TextOverlayStyle } from '../src/lib/sw/api';
import type { CanvasContext } from '../src/lib/sw/decoder';
import { cameraTextConfig } from '../src/lib/sw/text-overlay-format';

const asked: { family: string; url: string; weight?: string }[] = [];
let come: () => void;
let fail: () => void;
beforeEach(() => {
  vi.resetModules();
  asked.length = 0;
  const answer = new Promise<void>((done, refused) => { come = done; fail = () => refused(new Error()); });
  answer.catch(() => {});
  vi.stubGlobal('fonts', { add: () => {} });
  vi.stubGlobal('FontFace', class {
    constructor(family: string, url: string, { weight }: { weight?: string }) { asked.push({ family, url, weight }); }
    load() { return answer.then(() => this); }
  });
});
afterEach(() => { vi.unstubAllGlobals(); });

/** A canvas whose rounded letters are half as wide as the standard ones. */
function canvas() {
  const context = { canvas: { width: 960, height: 540 }, font: '', save() {}, restore() {},
    measureText: (text: string) => ({ width: text.length * (context.font.includes('sw-rounded') ? 5 : 10) }) };
  return context as unknown as CanvasContext;
}
const config = (style: Partial<TextOverlayStyle>, snapshot = '{name}') => {
  const whole = cameraTextConfig('Driveway', undefined, null, 'UTC');
  return { ...whole, style: { ...whole.style, ...style }, rows: [{ enabled: true, template: snapshot, anchor: 'top_right' as const, margin_pct: 2 }] };
};
const painter = { ratio: 1, shown: null };

it('Standard asks for no file, and Rounded for its own in each weight, once', async () => {
  const { textFor } = await import('../src/lib/sw/text-overlays');
  const context = canvas();
  expect(textFor(context, painter, config({}), {}).lines[0].font).toMatch(/^normal .* Menlo/);
  expect(asked).toEqual([]);
  for (const name of ['{name}', 'Gate']) for (const weight of ['regular', 'bold'] as const) textFor(context, painter, config({ font: 'rounded', weight }, name), {});
  expect(asked.map(({ url, weight }) => [url.match(/Nunito-\w+\.woff2/)?.[0], weight])).toEqual([['Nunito-Medium.woff2', 'normal'], ['Nunito-ExtraBold.woff2', 'bold']]);
});

it('shows the text at once, and lays the same text out again when the letters have come', async () => {
  const { textFor } = await import('../src/lib/sw/text-overlays');
  const { onTextFont } = await import('../src/lib/sw/text-font');
  const again = vi.fn();
  onTextFont(again);
  const context = canvas(), rounded = config({ font: 'rounded' });
  const first = textFor(context, painter, rounded, {});
  expect(first.lines[0].font).toContain('Menlo');
  expect(textFor(context, painter, rounded, {})).toBe(first);
  come();
  await vi.waitFor(() => expect(again).toHaveBeenCalledTimes(1));
  const then = textFor(context, painter, rounded, {});
  expect(then.lines[0].font).toMatch(/^normal .*sw-rounded/);
  // Its own widths, not the ones kept of the letters before: it still ends at the same edge.
  expect(then.lines[0].runs[0].advance).toBe(first.lines[0].runs[0].advance / 2);
  expect(then.lines[0].rect[0] + then.lines[0].rect[2]).toBeCloseTo(first.lines[0].rect[0] + first.lines[0].rect[2]);
});

it('a snapshot waits for the letters it uses, and for nothing else or when they can’t be had', async () => {
  const { fontsComing } = await import('../src/lib/sw/text-font');
  expect(fontsComing(undefined)).toBeNull();
  expect(fontsComing(config({}))).toBeNull();
  const waiting = fontsComing(config({ font: 'rounded' }));
  expect(waiting).not.toBeNull();
  fail();
  await waiting;
  expect(fontsComing(config({ font: 'rounded' }))).toBeNull();
});

it('has the files the script made, with their licence', async () => {
  const { createHash } = await import('node:crypto');
  const root = new URL('../../', import.meta.url);
  const sums = readFileSync(new URL('tools/fonts/SHA256SUMS', root), 'utf8').trim().split('\n').map((line) => line.split('  '));
  expect(sums).toHaveLength(3);
  for (const [sum, path] of sums) {
    expect(existsSync(new URL(path, root)), path).toBe(true);
    expect(createHash('sha256').update(readFileSync(new URL(path, root))).digest('hex'), path).toBe(sum);
  }
});
