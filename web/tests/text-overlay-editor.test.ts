import { describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import type { TextOverlay } from '../src/lib/sw/api';
import { cameraTextConfig, DEFAULT_TEXT_ROWS, DEFAULT_TEXT_STYLE } from '../src/lib/sw/text-overlay-format';
import {
  distanceProblem, exampleFrame, lookWords, neighbour, newText, patternAsShown, swapped, textAsShown, textProblem, unknownPiece, upwards, withPiece,
} from '../src/ui/settings/camera-text';
import { searchSettings, SECTIONS } from '../src/ui/settings/sections';
import Harness from './harness/TextOverlayEditorHarness.svelte';

const page = (mode: string) => {
  vi.stubGlobal('document', { visibilityState: 'visible', addEventListener: () => {}, removeEventListener: () => {} });
  try { return render(Harness, { props: { mode } as never }).body; } finally { vi.unstubAllGlobals(); }
};
const said = (body: string) => body.replace(/<!--[\s\S]*?-->/g, '').replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ');

// 29 December 2026: the editor was cramped, and in words nobody but its makers uses.
describe('the camera text editor', () => {
  it('has a row for each text: how it reads, where it is, its switch and Edit', () => {
    const body = page('viewing');
    expect(said(body)).toContain('Gate Bottom left Edit…');
    expect(body).toMatch(/role="switch"[^>]*aria-label="Gate, Bottom left"[^>]*checked/);
    expect(said(body)).toContain('Add Text…');
    for (const mode of ['viewing', 'following', 'own', 'preview-own', 'preview-following']) {
      expect(said(page(mode))).not.toMatch(/token|template|override|overlay|\{name\}/i);
    }
  });

  // 29 December 2026: "own text" was said of two things, and only the exceptions were listed.
  it('says first on a camera’s page which text it shows, and offers the other', () => {
    const following = page('following');
    expect(said(following)).toMatch(/^ Camera text Default text .*Use Custom Text .*Bottom left/);
    expect(following).not.toContain('data-text-edit');
    expect(said(page('own'))).toMatch(/^ Camera text Custom text .*Use Default Text .*No text is shown\. Add Text…/);
  });

  it('says of every camera in Viewing which text it shows, in the same words, with the way back from a custom one', () => {
    const own = page('preview-own');
    expect(said(own)).toMatch(/Text on each camera Gate Custom text : none shown · Camera disabled Use Default Text Open/);
    expect(own).toContain('href="/settings/cameras/gate?row=camera-text"');
    expect(own).toContain('aria-label="Use Default Text for Gate"');
    const following = said(page('preview-following'));
    expect(following).toMatch(/Text on each camera Gate Default text · Camera disabled Open/);
    expect(following).not.toContain('Use Default Text');
    for (const mode of ['viewing', 'following', 'own', 'preview-own', 'preview-following']) expect(said(page(mode))).not.toMatch(/own text/i);
  });

  it('is found in Settings as camera text and as overlays, and so is what the cameras add themselves', () => {
    const at = (typed: string) => searchSettings(typed, SECTIONS, ['analysis.v1', 'video.camera_text']).map(({ section, row }) => `${section.id}/${row?.id}`);
    for (const typed of ['camera text', 'overlay', 'overlays']) expect(at(typed), typed).toEqual(expect.arrayContaining(['viewing/camera-text', 'device/show-camera-text']));
    for (const typed of ['font style', 'rounded']) expect(at(typed), typed).toEqual(['viewing/camera-text']);
    expect(said(page('preview-following'))).toMatch(/Font Style Standard, white/);
    for (const typed of ['overlay', 'osd', 'burned in', 'timestamp']) expect(at(typed), typed).toContain('viewing/text-in-video');
  });
});

describe('a camera’s texts', () => {
  const config = cameraTextConfig('Back-slider', undefined, null, 'UTC');
  const frame = exampleFrame({ pts: Date.UTC(2026, 11, 29, 8, 39, 29) * 1000, width: undefined }, 0);
  const row = (template: string, anchor: TextOverlay['anchor'] = 'top_left'): TextOverlay => ({ enabled: true, template, anchor, margin_pct: 2 });

  it('read as they do on the picture', () => {
    expect(['{name}', '{time}', '{resolution} {fps}', '{nope}'].map((each) => textAsShown(each, config, frame))).toEqual(['Back-slider', '08:39:29', '3840×2160 20', '{nope}']);
    expect(patternAsShown('date', 'EEE, MMM d', config, frame)).toBe('Tue, Dec 29');
    expect(unknownPiece('{name} {nope}')).toBe('{nope}');
    expect(unknownPiece('{name}')).toBeNull();
  });

  it('take a piece where the caret is, and in place of what is selected', () => {
    expect(withPiece('At  now', 'time', 3, 3)).toEqual({ text: 'At {time} now', caret: 9 });
    expect(withPiece('At noon', 'time', 3, 7)).toEqual({ text: 'At {time}', caret: 9 });
  });

  it('change turns only with one at the same place, the first at the foot being the lowest', () => {
    const rows = [row('a'), row('b', 'top_right'), row('c'), row('d', 'bottom_left'), row('e', 'bottom_left')];
    expect([neighbour(rows, 0, 1), neighbour(rows, 0, -1), neighbour(rows, 1, 1), neighbour(rows, 2, -1)]).toEqual([2, null, null, 0]);
    expect(swapped(rows, 0, 2).map(({ template }) => template).join('')).toBe('cbade');
    expect(neighbour(rows, 3, upwards('bottom_left'))).toBe(4);
  });

  it('start with what and where there is none yet, and are saved only when they can be', () => {
    expect(newText(DEFAULT_TEXT_ROWS)).toEqual({ enabled: true, template: '{date}', anchor: 'bottom_left', margin_pct: 2 });
    expect(textProblem(row('Gate'))).toBeNull();
    for (const bad of [row(' '), row('x'.repeat(257))]) expect(textProblem(bad)).not.toBeNull();
    expect(distanceProblem(row('Gate'))).toBeNull();
    for (const bad of [13, -1, 1.5, NaN]) expect(distanceProblem({ ...row('Gate'), margin_pct: bad }), String(bad)).not.toBeNull();
  });

  it('say how they look in plain words', () => {
    expect(lookWords(DEFAULT_TEXT_STYLE)).toBe('Standard, white, 3% of the picture’s height, with a shadow');
    expect(lookWords({ ...DEFAULT_TEXT_STYLE, font: 'rounded', weight: 'bold', color: '#ff7400', edge: 'none', background: 'box', opacity_pct: 80 }))
      .toBe('Rounded bold, #FF7400, 3% of the picture’s height, on a dark box, 80% solid');
  });
});
