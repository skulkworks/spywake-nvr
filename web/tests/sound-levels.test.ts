// A camera's own sound settings: which sliders its page and the panel beside its speaker show, and that one is sent only
// when it is let go. The words and who sees what are shared with the apps (`SoundLevelsTests`).
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { SoundLevels } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { CameraLevels, hasArrow, LevelSlider, LEVELS_ARROW, LEVELS_ASKING, LEVELS_HEADING, levelRows, OWN_VOLUME, panelRows, type LevelItem, type LevelView } from '../src/ui/settings/sound-levels';

const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/sound-levels.json', import.meta.url), 'utf8')) as {
  arrow: string; heading: string; asking: string; rows: { key: string; title: string; help?: string }[]; lines: Record<string, string>;
  cases: { who: string; ownVolume: boolean; admin: boolean; capability: boolean; levels: SoundLevels | null; rows: string[]; arrowWhenOff: boolean }[];
};

const ok = (value: SoundLevels): Result<SoundLevels> => ({ ok: true, value, headers: new Headers(), status: 200 });
const no = (code: 'camera_refused' | 'camera_unavailable'): Result<SoundLevels> =>
  ({ ok: false, kind: 'api', code, error: { code, message: 'The camera isn’t answering.' }, status: 409 });
const settled = () => new Promise((done) => setTimeout(done));

/** A noise reduction slider at 50 whose sends are answered with `answers` in turn, and its reads with `reads`. */
function slider(answers: Result<SoundLevels>[], reads: Result<SoundLevels> = no('camera_unavailable')) {
  const sent: SoundLevels[] = [];
  let view: LevelView = { value: 50, line: null };
  const { on } = new LevelSlider({ key: 'noise_reduction', value: 50 }, {
    send: async (change) => { sent.push(change); return answers.shift()!; },
    read: async () => reads,
    show: (next) => { view = next; },
  });
  const at = (value: number) => ({ currentTarget: { value: String(value) } });
  return { sent, view: () => view, move: (value: number) => on.oninput(at(value)), letGo: (value: number) => on.onchange(at(value)) };
}

describe('a camera’s sound sliders', () => {
  it('shows a slider only for a value the camera answered with, 0 included', () => {
    const shown = (levels: SoundLevels | null) => levelRows(levels).map(({ key, value }) => [key, value]);
    expect(shown({ microphone: 100, noise_reduction: 0, speaker: 100 })).toEqual([['microphone', 100], ['noise_reduction', 0], ['speaker', 100]]);
    expect(shown({ microphone: 100, noise_reduction: 50 })).toEqual([['microphone', 100], ['noise_reduction', 50]]);
    expect(shown({})).toEqual([]);
    expect(shown(null)).toEqual([]);
  });

  it('sends nothing while it moves, and once when it is let go', async () => {
    const one = slider([ok({ noise_reduction: 15 })]);
    for (const value of [40, 30, 20, 15]) one.move(value);
    await settled();
    expect([one.sent, one.view().value]).toEqual([[], 15]);
    one.letGo(15);
    await settled();
    expect(one.sent).toEqual([{ noise_reduction: 15 }]);
    expect(one.view()).toEqual({ value: 15, line: null });
  });

  it('let go again while a change is on its way, only the last place is sent after it', async () => {
    const one = slider([ok({ noise_reduction: 40 }), ok({ noise_reduction: 20 })]);
    for (const value of [40, 30, 20]) { one.move(value); one.letGo(value); }
    await settled();
    expect(one.sent).toEqual([{ noise_reduction: 40 }, { noise_reduction: 20 }]);
    expect(one.view()).toEqual({ value: 20, line: null });
  });

  it('goes back to what the camera has, and says so, when it refuses, takes another value or doesn’t answer', async () => {
    const after = async (answer: Result<SoundLevels>, reads?: Result<SoundLevels>) => {
      const one = slider([answer], reads);
      one.move(15);
      one.letGo(15);
      await settled();
      return [one.view().value, one.view().line?.text];
    };
    const { lines } = shared;
    expect(await after(no('camera_refused'))).toEqual([50, lines.refused]);
    expect(await after(ok({ noise_reduction: 20 }))).toEqual([20, lines.took20]);
    expect(await after(no('camera_unavailable'))).toEqual([50, lines.silent]);
    expect(await after(no('camera_unavailable'), ok({ noise_reduction: 50 }))).toEqual([50, lines.still50]);
    expect(await after({ ok: false, kind: 'network', message: '' })).toEqual([50, lines.noServer]);
    // Made after all, although the answer was lost.
    expect(await after(no('camera_unavailable'), ok({ noise_reduction: 15 }))).toEqual([15, undefined]);
  });

  it('beside the speaker, each person has the rows meant for them, in the apps’ words and order', () => {
    expect([LEVELS_ARROW, LEVELS_HEADING, LEVELS_ASKING]).toEqual([shared.arrow, shared.heading, shared.asking]);
    expect([{ key: 'volume', title: OWN_VOLUME }, ...levelRows({ microphone: 1, noise_reduction: 1, speaker: 1 }).map(({ key, title, help }) => ({ key, title, help }))]).toEqual(shared.rows);
    for (const { who, rows, arrowWhenOff, ...given } of shared.cases) {
      expect(panelRows(given), who).toEqual(rows);
      expect(hasArrow(rows, { on: false, open: false }), who).toBe(arrowWhenOff);
      expect(hasArrow(rows, { on: true, open: false }), who).toBe(rows.length > 0);
    }
  });

  it('read again as the panel opens: another value shows, but not over one being moved, and silence takes nothing away', async () => {
    let items: readonly LevelItem[] = [];
    const reads = [ok({ microphone: 100, speaker: 40 }), ok({ microphone: 80, speaker: 30 }), no('camera_unavailable')];
    const levels = new CameraLevels({ read: async () => reads.shift()!, send: async (change) => ok(change), show: (next) => { items = next; } });
    const seen = () => items.map(({ row, view }) => [row.key, view.value]);
    await levels.load();
    expect(seen()).toEqual([['microphone', 100], ['speaker', 40]]);
    items[1].on.oninput({ currentTarget: { value: '70' } });
    await levels.load();
    expect(seen()).toEqual([['microphone', 80], ['speaker', 70]]);
    await levels.load();
    expect(seen()).toEqual([['microphone', 80], ['speaker', 70]]);
  });
});
