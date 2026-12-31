import { describe, expect, it } from 'vitest';
import type { Camera, PutCamera, PutViewing, TextOverlay, Viewing } from '../src/lib/sw/api';
import { DEFAULT_TEXT_ROWS, DEFAULT_TEXT_STYLE } from '../src/lib/sw/text-overlay-format';
import { cameraText, CLASH, NOT_SAVED, sameText, TextSaves, viewingText, type TextChange } from '../src/ui/settings/camera-text-save';

const row = (template: string): TextOverlay => ({ enabled: true, template, anchor: 'top_left', margin_pct: 2 });
const refused = (status: number) => ({ ok: false as const, kind: 'api' as const, code: 'unknown' as const, status, error: { code: 'x', message: 'x' } });
const ok = <T>(value: T) => ({ ok: true as const, value, headers: new Headers(), status: 200 });

/** A server with a Viewing item and one camera, and a page whose own copy of them is behind until `arrive`. */
function server() {
  const own = { rows: [...DEFAULT_TEXT_ROWS] as TextOverlay[] };
  const at = {
    viewing: { id: 'v', version: 5, value: { not_moving: 'faint', labels: 'class', default_text_overlays: own.rows, text_overlay_style: DEFAULT_TEXT_STYLE, date_pattern: 'yyyy-MM-dd', time_pattern: 'HH:mm:ss' } as unknown as Viewing },
    camera: { id: 'c', version: 9, value: { name: 'Gate', enabled: true, endpoints: {}, settings: { main: [], sub: [] }, text_overlays_follow_defaults: true } as unknown as Camera },
  };
  const page = { viewing: at.viewing, camera: at.camera };
  const sent: (PutViewing | PutCamera)[] = [];
  let fail = 0;
  const client = {
    viewing: async () => ok(at.viewing), camera: async () => ok(at.camera),
    putViewing: async (body: PutViewing, match: string) => {
      sent.push(body);
      if (fail && !--fail) return refused(500);
      if (match !== `"${at.viewing.version}"`) return refused(412);
      at.viewing = { ...at.viewing, version: at.viewing.version + 1, value: { ...at.viewing.value, ...body } as Viewing };
      return ok(at.viewing);
    },
    putCamera: async (_: string, body: PutCamera, { match }: { match: string }) => {
      sent.push(body);
      const { text_overlays_viewing_version: copied, ...rest } = body;
      if (match !== `"${at.camera.version}"` || (copied !== undefined && copied !== at.viewing.version)) return refused(412);
      const follows = rest.text_overlays_follow_defaults ?? (rest.text_overlays ? false : at.camera.value.text_overlays_follow_defaults);
      at.camera = { ...at.camera, version: at.camera.version + 1, value: { ...at.camera.value, ...rest, text_overlays_follow_defaults: follows } as unknown as Camera };
      return ok(at.camera);
    },
  } as never;
  let shown: TextChange = {};
  const defaults = new TextSaves(viewingText(client, () => page.viewing), (draft) => { shown = draft; });
  const camera = new TextSaves(cameraText(client, 'c', () => page.camera, () => page.viewing), (draft) => { shown = draft; });
  return {
    at, sent, defaults, camera, shown: () => shown, failAt: (n: number) => { fail = n; },
    arrive() { Object.assign(page, at); defaults.arrived(); camera.arrived(); },
    elsewhere(value: Partial<Viewing>) { at.viewing = { ...at.viewing, version: at.viewing.version + 1, value: { ...at.viewing.value, ...value } }; },
  };
}

describe('saving camera text', () => {
  it('goes through beside a change to something else in Viewing, which stays', async () => {
    const s = server();
    s.elsewhere({ not_moving: 'hidden', time_format: '12h' });
    expect(await s.defaults.change({ rows: [row('Gate')] })).toBeNull();
    expect(s.at.viewing.value).toMatchObject({ not_moving: 'hidden', time_format: '12h', default_text_overlays: [{ template: 'Gate' }] });
  });

  it('is refused only when somebody changed the same text', async () => {
    const s = server();
    s.elsewhere({ default_text_overlays: [row('Theirs')] });
    expect(await s.defaults.change({ date: 'dd.MM.yyyy' })).toBeNull();
    s.elsewhere({ default_text_overlays: [row('Theirs again')] });
    expect(await s.defaults.change({ rows: [row('Mine')] })).toBe(CLASH);
    expect(s.at.viewing.value.default_text_overlays).toEqual([row('Theirs again')]);
  });

  it('keeps what was saved, and what else was changed, when one change fails', async () => {
    const s = server();
    s.failAt(2);
    const rows = [row('Gate')];
    const answers = await Promise.all([s.defaults.change({ rows }), s.defaults.change({ date: 'dd.MM.yyyy' })]);
    expect(answers).toEqual([null, NOT_SAVED]);
    expect(s.shown()).toEqual({ rows });
    // Another failure, before the page has the first: the saved one still shows.
    s.failAt(1);
    expect(await s.defaults.change({ time: 'HH:mm' })).toBe(NOT_SAVED);
    expect(s.shown()).toEqual({ rows });
    s.arrive();
    expect(s.shown()).toEqual({});
  });

  it('gives a camera its own text and puts it back, each at once after the other', async () => {
    const s = server();
    expect(await s.camera.change({ rows: [...DEFAULT_TEXT_ROWS] })).toBeNull();
    expect(s.sent[0]).toMatchObject({ text_overlays_viewing_version: 5 });
    // Viewing moves on; the camera has its own text now, so that is nothing to it, though the page doesn't know yet.
    s.elsewhere({ default_text_overlays: [row('Theirs')] });
    expect(await s.camera.change({ rows: [row('Mine')] })).toBeNull();
    expect(s.sent[1]).not.toHaveProperty('text_overlays_viewing_version');
    expect(await s.camera.change({ rows: 'defaults' })).toBeNull();
    expect(s.sent).toHaveLength(3);
    expect(s.at.camera.value.text_overlays_follow_defaults).toBe(true);
  });

  it('copies the defaults again after an unrelated change to Viewing, and not after one to them', async () => {
    const s = server();
    s.elsewhere({ not_moving: 'hidden' });
    expect(await s.camera.change({ rows: [...DEFAULT_TEXT_ROWS] })).toBeNull();
    const t = server();
    t.elsewhere({ default_text_overlays: [row('Theirs')] });
    expect(await t.camera.change({ rows: [...DEFAULT_TEXT_ROWS] })).toBe(CLASH);
  });

  it('compares what a text says, not how the server writes it', () => {
    expect(sameText({ ...row('a'), style: undefined }, { style: null, ...row('a') })).toBe(true);
    expect(sameText({ ...row('a'), style: { color: '#ff7400' } }, { ...row('a'), style: { font: null, color: '#FF7400' } })).toBe(true);
    expect(sameText([row('a')], [row('b')])).toBe(false);
  });
});
