// Recording: the Record pop-up's nine combinations and "sub differs",
// sources (a camera's own value, a preset's, the defaults'), Use default showing a preset's source, the UI's limits
// that keep a stored value outside them, a 412 through the engine, Delete Preset refused while cameras follow it, and
// the retention estimate's paths against a fake server: nothing goes (no sheet), something goes, incomplete, a stale
// preview, an expired one, a 412 on the estimate, and the server busy (429).
import { afterEach, describe, expect, it, vi } from 'vitest';
import effectiveFixture from '../../crates/sw-api/fixtures/effective.json';
import previewFixture from '../../crates/sw-api/fixtures/retention-preview.json';
import templateFixture from '../../crates/sw-api/fixtures/template.json';
import type { ApiError, Camera, RetentionChange, RetentionPreview, Template } from '../src/lib/sw/api';
import type { Result, RetentionApplied } from '../src/lib/sw/control';
import { ItemWriter, Lifetime, type EngineContext, type Item, type ReplaceAdapter } from '../src/ui/settings/engine';
import { RECORD_CHOICES, recordChoice } from '../src/ui/settings/camera-facts';
import { leafKey as leafKeyOf } from '../src/ui/settings/fields';
import { outcomeLine } from '../src/ui/settings/lines';
import {
  effects, entry, keepWords, layersFor, moved, ownSummary, policyFields, presetChange, presetSummary, recordChange, resolve,
  conflictWords, estimated, hasOwnRecording, outcomeWords, recordWords, rowValue, setChange, simple, sourceWords, stopped, touchesLimits, useDefaultChange,
  TIMED_STILL_BYTES, TIMED_STILLS_CHOICES, TIMED_STILLS_MEASURE_MIN, timedStillsCameraFigures, timedStillsEstimate, timedStillsEstimateFor, timedStillsEvery, timedStillsHelp, timedStillsPerDay, timedStillsStatusNowMs, timedStillsWords,
  type Layers, type Profiles,
} from '../src/ui/settings/recording';
import { copyBody, copyEffect, moveSheet, presetUsers, SECTION_KEYS } from '../src/ui/settings/recording-writes';
import { estimateLines, incompleteLines, itemPlan, nothingGoes, RetentionFlow, type RetentionClient, type RetentionPlan } from '../src/ui/settings/retention';
import { retentionChange } from '../src/ui/settings/recording';

const CAMERA = '00000000-0000-4000-8000-000000000002';
const PRESET = templateFixture.id;
const LOCATION = '00000000-0000-4000-8000-000000000004';
const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const refused = (status: number, code: string, extra: Partial<ApiError> = {}): Result<never> =>
  ({ ok: false, kind: 'api', code: code as never, error: { code, message: code, ...extra }, status });
const context: EngineContext = { connected: () => true };

/** The fixture's defaults: every key of `effective.json` from the server layer, as the defaults item holds them. */
function fixtureDefaults(): Profiles {
  const pick = (stream: 'main' | 'sub') => effectiveFixture.values[stream].map((each) => ({ key: each.setting.key, value: each.setting.value }));
  const defaults = { main: pick('main'), sub: pick('sub') };
  // The fixture's camera and preset values aren't the defaults: the defaults keep 30 days → none, continuous main.
  defaults.main = defaults.main.map((leaf) => (leaf.key === 'mode' ? { key: 'mode', value: 'continuous' } : leaf.key === 'max_age_us' ? { key: 'max_age_us', value: 0 } : leaf));
  return defaults;
}

const camera = (settings: Profiles, templateId: string | null = null): Camera => ({
  name: 'Front porch', enabled: true, state: 'hidden', endpoints: { main: 'rtsp://192.0.2.10/main', sub: 'rtsp://192.0.2.10/sub' },
  template_id: templateId, settings,
});
const preset = templateFixture.value as Template;

describe('the Record pop-up (3.6)', () => {
  const table: [string, string, string][] = [
    ['Main and sub all the time', 'continuous', 'continuous'],
    ['Sub all the time, main around events', 'incidents', 'continuous'],
    ['Both around events', 'incidents', 'incidents'],
    ['Sub all the time, no main', 'off', 'continuous'],
    ['Don’t record: live only', 'off', 'off'],
    ['Main all the time, sub around events', 'continuous', 'incidents'],
    ['Main all the time, no sub', 'continuous', 'off'],
    ['Main around events, no sub', 'incidents', 'off'],
    ['Sub around events, no main', 'off', 'incidents'],
  ];

  it('has the nine combinations in the design’s order, the five people use first', () => {
    expect(RECORD_CHOICES.map((choice) => [choice.label, choice.main, choice.sub])).toEqual(table);
    expect(RECORD_CHOICES.map((choice) => choice.common)).toEqual([true, true, true, true, true, false, false, false, false]);
  });

  it.each(table)('“%s” is main %s and sub %s, both ways, and writes both modes in one PUT', (label, main, sub) => {
    expect(recordChoice(main, sub)?.label).toBe(label);
    const choice = RECORD_CHOICES.find((each) => each.label === label)!;
    const change = recordChange<Camera>({ kind: 'camera', id: CAMERA }, choice);
    expect(change.fields).toEqual(['settings.main.mode', 'settings.sub.mode']);
    expect(change.row).toBe(true);
    const after = change.apply(camera({ main: [{ key: 'max_age_us', value: 1 }], sub: [] }));
    expect(after.settings.main).toEqual([{ key: 'max_age_us', value: 1 }, { key: 'mode', value: main }]);
    expect(after.settings.sub).toEqual([{ key: 'mode', value: sub }]);
  });
});

describe('sources and “sub differs” (3.2, 3.6)', () => {
  const defaults = fixtureDefaults();

  it('a simple row shows the main stream’s value and whether sub differs', () => {
    const layers: Layers = { defaults, preset: null, camera: camera({ main: [{ key: 'pre_roll_us', value: 8_000_000 }], sub: [] }) };
    const row = simple(layers, { kind: 'camera', id: CAMERA }, 'pre_roll_us');
    expect(row).toMatchObject({ value: 8_000_000, differs: true, own: true });
    expect(simple(layers, { kind: 'camera', id: CAMERA }, 'post_roll_us')).toMatchObject({ value: 10_000_000, differs: false, own: false });
  });

  it('resolves the camera’s own value, then the preset’s, then the defaults’, and says where each comes from', () => {
    const layers: Layers = { defaults, preset: { id: PRESET, value: preset }, camera: camera({ main: [{ key: 'max_age_us', value: 30 * 86_400_000_000 }], sub: [] }, PRESET) };
    const target = { kind: 'camera', id: CAMERA } as const;
    const name = () => 'Incident main';
    expect(sourceWords(target, resolve(layers, 'main', 'max_age_us'), name)).toEqual({ own: true, text: 'Own value' });
    expect(sourceWords(target, resolve(layers, 'main', 'mode'), name)).toEqual({ own: false, text: 'From Incident main' });
    expect(sourceWords(target, resolve(layers, 'main', 'pre_roll_us'), name)).toEqual({ own: false, text: 'Default' });
    expect(sourceWords({ kind: 'defaults' }, resolve(layers, 'main', 'pre_roll_us'), name)).toBeNull();
    expect(sourceWords({ kind: 'preset', id: PRESET }, resolve({ ...layers, camera: null }, 'main', 'mode'), name)).toEqual({ own: true, text: 'Set in this preset' });
  });

  it('Use default removes the camera’s own value, and the row then shows the preset’s value and source when one applies', () => {
    const own = camera({ main: [{ key: 'mode', value: 'continuous' }], sub: [{ key: 'mode', value: 'continuous' }] }, PRESET);
    const target = { kind: 'camera', id: CAMERA } as const;
    const before: Layers = { defaults, preset: { id: PRESET, value: preset }, camera: own };
    expect(resolve(before, 'main', 'mode')).toEqual({ value: 'continuous', source: 'camera' });
    const change = useDefaultChange<Camera>(target, ['main', 'sub'], ['mode']);
    const after: Layers = { ...before, camera: change.apply(own) };
    expect(after.camera!.settings).toEqual({ main: [], sub: [] });
    expect(resolve(after, 'main', 'mode')).toEqual({ value: 'incidents', source: 'template', presetId: PRESET });
    expect(sourceWords(target, resolve(after, 'main', 'mode'), () => 'Incident main')?.text).toBe('From Incident main');
    // The sub stream has nothing in the preset: the defaults again.
    expect(resolve(after, 'sub', 'mode')).toEqual({ value: 'continuous', source: 'server' });
  });

  it('layers follow the preset the camera names, and a preset alone sits on the defaults', () => {
    const mirror = { defaults, presets: new Map([[PRESET, preset]]), cameras: new Map([[CAMERA, camera({ main: [], sub: [] }, PRESET)]]) };
    expect(layersFor({ kind: 'camera', id: CAMERA }, mirror)?.preset?.id).toBe(PRESET);
    expect(layersFor({ kind: 'preset', id: PRESET }, mirror)).toMatchObject({ camera: null, preset: { id: PRESET } });
    expect(layersFor({ kind: 'preset', id: 'gone' }, mirror)).toBeNull();
  });

  it('a camera’s own values in a line', () => {
    const own = camera({ main: [{ key: 'mode', value: 'continuous' }, { key: 'max_age_us', value: 30 * 86_400_000_000 }], sub: [{ key: 'mode', value: 'continuous' }, { key: 'max_age_us', value: 30 * 86_400_000_000 }] });
    expect(ownSummary(own, () => 'Footage')).toBe('Record: main and sub all the time · Keep footage: 30 days');
  });
});

describe('the UI’s limits for new entries (3.6)', () => {
  it('keeps a valid stored value outside them until someone changes it', () => {
    // 30 s before an event, set through the API: shown and kept as it is.
    expect(entry('pre_roll_us', '30', 30_000_000)).toEqual({ kind: 'keep' });
    // A new entry outside the limits is refused with the limit's words, and the stored value stays.
    expect(entry('pre_roll_us', '25', 30_000_000)).toEqual({ kind: 'refuse', words: 'Before an event can be 0 to 20 s.' });
    expect(entry('pre_roll_us', '-1', 5_000_000).kind).toBe('refuse');
    expect(entry('pre_roll_us', '', 5_000_000).kind).toBe('refuse');
    expect(entry('pre_roll_us', '12', 30_000_000)).toEqual({ kind: 'set', us: 12_000_000 });
    expect(entry('post_roll_us', '600', 10_000_000)).toEqual({ kind: 'set', us: 600_000_000 });
    expect(entry('post_roll_us', '601', 10_000_000)).toEqual({ kind: 'refuse', words: 'After an event can be 0 to 10 min.' });
    expect(entry('post_roll_us', '900', 900_000_000)).toEqual({ kind: 'keep' });
  });
});

describe('what a change does to the cameras (4.7)', () => {
  const defaults = fixtureDefaults();
  const mirror = {
    defaults,
    presets: new Map([[PRESET, preset]]),
    cameras: new Map<string, Camera>([
      [CAMERA, camera({ main: [], sub: [] })],
      ['b', { ...camera({ main: [], sub: [] }, PRESET), name: 'Barn' }],
      ['c', { ...camera({ main: [{ key: 'mode', value: 'continuous' }], sub: [{ key: 'mode', value: 'continuous' }] }), name: 'Carport' }],
    ]),
  };

  it('Don’t record on the defaults stops every camera that follows them, not one with its own modes', () => {
    const choice = RECORD_CHOICES.find((each) => each.id === 'off')!;
    const after = recordChange<Profiles>({ kind: 'defaults' }, choice).apply(defaults);
    const stops = stopped(effects({ kind: 'defaults' }, after, mirror));
    // Barn's main follows its preset (incidents): only its sub stops. Carport keeps its own.
    expect(stops).toEqual([{ cameraId: CAMERA, streams: ['main', 'sub'] }, { cameraId: 'b', streams: ['sub'] }]);
  });

  it('a new location on a preset moves only its followers', () => {
    const after = setChange<Template>({ kind: 'preset', id: PRESET }, ['main', 'sub'], 'location_id', 'elsewhere').apply(preset);
    expect(moved(effects({ kind: 'preset', id: PRESET }, after, mirror))).toEqual([
      { cameraId: 'b', streams: [{ stream: 'main', from: LOCATION, to: 'elsewhere' }, { stream: 'sub', from: LOCATION, to: 'elsewhere' }] },
    ]);
  });

  it('a move names each moved stream from its own location to its own destination', () => {
    // Main already records to "elsewhere", sub to the fixture's location: Save to "elsewhere" moves only sub.
    const own = { ...mirror, cameras: new Map([[CAMERA, camera({ main: [{ key: 'location_id', value: 'elsewhere' }], sub: [{ key: 'location_id', value: LOCATION }] })]]) };
    const after = setChange<Camera>({ kind: 'camera', id: CAMERA }, ['main', 'sub'], 'location_id', 'elsewhere').apply(own.cameras.get(CAMERA)!);
    const moves = moved(effects({ kind: 'camera', id: CAMERA }, after, own));
    expect(moves).toEqual([{ cameraId: CAMERA, streams: [{ stream: 'sub', from: LOCATION, to: 'elsewhere' }] }]);
    const names = (id: unknown) => (id === LOCATION ? 'Disk One 8TB' : id === 'elsewhere' ? 'Disk Two 2TB' : 'Nowhere');
    const cameraNames = (id: string) => (id === CAMERA ? 'Front porch' : 'Barn');
    expect(moveSheet(moves, true, cameraNames, names)).toEqual({
      title: 'Record Front porch’s sub stream to Disk Two 2TB?',
      text: ['New footage goes there. Footage already on Disk One 8TB stays there and plays as before. Recording restarts, leaving a short gap.'],
    });
    // Both streams from one drive to another: the design's words.
    const both = [{ cameraId: CAMERA, streams: [{ stream: 'main', from: LOCATION, to: 'elsewhere' }, { stream: 'sub', from: LOCATION, to: 'elsewhere' }] }] as const;
    expect(moveSheet(both, true, cameraNames, names).title).toBe('Record Front porch to Disk Two 2TB?');
    // Each stream to a different drive (a preset that sets them apart): a line for each.
    const apart = [{ cameraId: CAMERA, streams: [{ stream: 'main', from: LOCATION, to: 'elsewhere' }, { stream: 'sub', from: 'elsewhere', to: LOCATION }] }] as const;
    expect(moveSheet(apart, true, cameraNames, names)).toEqual({
      title: 'Record Front porch to new locations?',
      text: [
        'Main stream: from Disk One 8TB to Disk Two 2TB.', 'Sub stream: from Disk Two 2TB to Disk One 8TB.',
        'New footage goes to each stream’s new location. Footage already recorded stays where it is and plays as before. Recording restarts, leaving a short gap.',
      ],
    });
    // Two cameras, each named with its own streams.
    const two = [both[0], { cameraId: 'b', streams: [{ stream: 'sub', from: 'elsewhere', to: LOCATION }] }] as const;
    expect(moveSheet(two, false, cameraNames, names)).toEqual({
      title: 'Record 2 cameras to new locations?',
      text: [
        'Front porch: from Disk One 8TB to Disk Two 2TB.', 'Barn’s sub stream: from Disk Two 2TB to Disk One 8TB.',
        'New footage goes to each stream’s new location. Footage already recorded stays where it is and plays as before. Recording restarts, leaving a short gap.',
      ],
    });
  });

  it('limits and the preset a camera follows go through the estimate; the rest are PUTs', () => {
    expect(touchesLimits(setChange({ kind: 'defaults' }, ['main', 'sub'], 'max_age_us', 1).fields)).toBe(true);
    expect(touchesLimits(setChange({ kind: 'defaults' }, ['sub'], 'max_bytes', 1).fields)).toBe(true);
    expect(touchesLimits(presetChange(PRESET).fields)).toBe(true);
    expect(touchesLimits(setChange({ kind: 'defaults' }, ['main', 'sub'], 'pre_roll_us', 1).fields)).toBe(false);
    expect(touchesLimits(setChange({ kind: 'defaults' }, ['main', 'sub'], 'location_id', 'x').fields)).toBe(false);
    // A move can shorten retention on the destination: it is estimated too.
    expect(estimated(setChange({ kind: 'defaults' }, ['sub'], 'location_id', 'x').fields)).toBe(true);
    expect(estimated(setChange({ kind: 'defaults' }, ['main', 'sub'], 'max_age_us', 1).fields)).toBe(true);
    expect(estimated(setChange({ kind: 'defaults' }, ['main', 'sub'], 'pre_roll_us', 1).fields)).toBe(false);
  });
});

describe('Delete Preset and Copy', () => {
  it('names the cameras that follow a preset, which refuse its deletion', () => {
    const cameras = new Map<string, Item<Camera>>([
      ['a', { version: 1, value: { ...camera({ main: [], sub: [] }, PRESET), name: 'Mailbox' } }],
      ['b', { version: 1, value: { ...camera({ main: [], sub: [] }), name: 'Barn' } }],
    ]);
    expect(presetUsers(PRESET, cameras)).toEqual([{ id: 'a', name: 'Mailbox' }]);
    expect(presetUsers('other', cameras)).toEqual([]);
  });

  it('copy names the source’s and every target’s version', () => {
    const versions = new Map([['s', 3], ['h', 7], ['d', 9]]);
    expect(copyBody('s', ['recording', 'retention'], versions, ['h', 'd'])).toEqual({
      source: { camera_id: 's', version: 3 }, targets: [{ camera_id: 'h', version: 7 }, { camera_id: 'd', version: 9 }], sections: ['recording', 'retention'],
    });
    expect(copyBody('s', ['video'], versions, ['gone'])).toBeNull();
  });
});

// --- A 412 through the engine, and the retention estimate's paths -------------------------------------------------

/** One camera on a fake server: its item, the estimates and applies it was sent, and what each answers. */
class Server implements RetentionClient {
  item: Item<Camera>;
  readonly previews: RetentionChange[] = [];
  readonly applies: string[] = [];
  readonly puts: Camera[] = [];
  /** What the next estimates answer, in order; then `estimate`. */
  next: Result<RetentionPreview>[] = [];
  estimate: RetentionPreview = structuredClone(previewFixture) as RetentionPreview;
  /** What the next applies answer, in order; then the change is made. */
  nextApply: Result<RetentionApplied>[] = [];

  constructor(value: Camera) {
    this.item = { version: 4, value };
  }

  adapter(): ReplaceAdapter<unknown> {
    return {
      read: async () => ok({ ...this.item }),
      write: async (value, version) => {
        this.puts.push(value as Camera);
        if (version !== this.item.version) return refused(412, 'stale_version', { current_version: this.item.version });
        this.item = { version: this.item.version + 1, value: value as Camera };
        return ok({ ...this.item });
      },
      fields: policyFields({ kind: 'camera', id: CAMERA }),
    };
  }

  retentionPreview: RetentionClient['retentionPreview'] = async (body: RetentionChange): Promise<Result<RetentionPreview>> => {
    this.previews.push(structuredClone(body));
    if (body.kind === 'camera' && body.version !== this.item.version) return refused(412, 'stale_version', { current_version: this.item.version });
    return this.next.shift() ?? ok(structuredClone(this.estimate), 201);
  };

  applyRetention = async (id: string): Promise<Result<RetentionApplied>> => {
    this.applies.push(id);
    const answer = this.nextApply.shift();
    if (answer) return answer;
    const body = this.previews.at(-1)!;
    if (body.kind !== 'camera') throw new Error('camera changes only');
    this.item = { version: this.item.version + 1, value: { ...this.item.value, ...body.value } as Camera };
    return ok([{ id: CAMERA, ...this.item }]);
  };
}

const nothing = (): RetentionPreview => ({
  id: 'p-nothing', expires_us: 0,
  estimate: { at_us: 0, incomplete: [], cameras: [{ camera_id: CAMERA, streams: [{ stream: 'main', recorded_us: 0, bytes: 0, first_us: null, last_us: null }], events: 0 }] },
});

function keepFor(server: Server, days: number) {
  const target = { kind: 'camera', id: CAMERA } as const;
  const writer = new ItemWriter<unknown>(server.adapter(), context, { ...server.item });
  const baseline = writer.begin();
  const change = setChange<unknown>(target, ['main', 'sub'], 'max_age_us', days * 86_400_000_000);
  const flow = new RetentionFlow(server, context, itemPlan(target, writer, baseline, change, policyFields(target)));
  return { writer, flow };
}

describe('a 412 through the engine (4.2)', () => {
  it('a row change elsewhere to its own field is the row’s conflict line; to another field it is sent once more', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const target = { kind: 'camera', id: CAMERA } as const;
    const writer = new ItemWriter<unknown>(server.adapter(), context, { ...server.item });
    // Another device renames the camera: the before-event change is sent again on the new item, nothing shown.
    let baseline = writer.begin();
    server.item = { version: 5, value: { ...server.item.value, name: 'Porch' } };
    const saved = await writer.save(baseline, setChange<unknown>(target, ['main', 'sub'], 'pre_roll_us', 8_000_000));
    expect(saved.kind).toBe('saved');
    expect((server.item.value as Camera).name).toBe('Porch');
    // Another device sets before an event on the camera: the conflict line names its value and offers this one.
    baseline = writer.begin();
    server.item = { version: server.item.version + 1, value: { ...server.item.value, settings: { main: [{ key: 'pre_roll_us', value: 3_000_000 }], sub: [{ key: 'pre_roll_us', value: 3_000_000 }] } } };
    const outcome = await writer.save(baseline, setChange<unknown>(target, ['main', 'sub'], 'pre_roll_us', 12_000_000));
    expect(outcome.kind).toBe('conflict');
    const say = (value: unknown) => `${((value as Camera).settings.main.find((leaf) => leaf.key === 'pre_roll_us')?.value as number) / 1e6} s`;
    expect(outcomeLine(outcome, { say, shown: server.item.value })).toEqual({
      tone: 'slow', text: 'Changed on another device a moment ago, to 3 s, so your change to 12 s wasn’t made.',
      action: { label: 'Change to 12 s', kind: 'change-to' },
    });
  });
});

describe('the retention estimate (4.7)', () => {
  it('applies at once, with no sheet, when the estimate is complete and nothing goes', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    server.next = [ok(nothing(), 201)];
    const { flow, writer } = keepFor(server, 14);
    const step = await flow.estimate();
    expect(step.kind).toBe('saved');
    expect(server.applies).toEqual(['p-nothing']);
    expect(writer.item?.version).toBe(5);
  });

  it('asks with the estimate when footage goes, and applies only once confirmed', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    const step = await flow.estimate();
    expect(step.kind).toBe('ask');
    expect(server.applies).toEqual([]);
    expect(server.previews[0]).toMatchObject({ kind: 'camera', id: CAMERA, version: 4 });
    expect((await flow.apply()).kind).toBe('saved');
    expect(server.applies).toEqual([previewFixture.id]);
  });

  it('an incomplete estimate always asks, even when nothing it counted goes, naming the location', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const incomplete = nothing();
    incomplete.estimate.incomplete = [{ location_id: LOCATION, name: 'Disk Two 2TB', reason: 'away' }];
    server.next = [ok(incomplete, 201)];
    const { flow } = keepFor(server, 14);
    const step = await flow.estimate();
    expect(step.kind).toBe('ask');
    expect(server.applies).toEqual([]);
    expect(nothingGoes(incomplete.estimate)).toBe(false);
    expect(incompleteLines(incomplete.estimate, 1)).toEqual(['“Disk Two 2TB” isn’t connected, so footage this camera recorded there isn’t counted. It goes too once the drive is back.']);
  });

  it('events that can’t be counted are not nothing: it asks', () => {
    const unknown = nothing();
    unknown.estimate.cameras[0].events = null;
    expect(nothingGoes(unknown.estimate)).toBe(false);
  });

  it('a stale preview asks again with the new figures, and nothing is written until confirmed again', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    server.nextApply = [refused(409, 'stale_preview')];
    const changed = structuredClone(previewFixture) as RetentionPreview;
    changed.id = 'p-again';
    changed.estimate.cameras[0].events = 300;
    server.next = [ok(changed, 201)];
    const again = await flow.apply();
    expect(again).toMatchObject({ kind: 'ask', again: true, preview: { id: 'p-again' } });
    expect(server.applies).toEqual([previewFixture.id]);
    expect(server.previews).toHaveLength(2);
    expect((await flow.apply()).kind).toBe('saved');
    expect(server.applies).toEqual([previewFixture.id, 'p-again']);
  });

  it('an expired preview (404) is estimated again, and asked again when its figures differ', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    await flow.estimate();
    server.nextApply = [refused(404, 'not_found')];
    const changed = structuredClone(previewFixture) as RetentionPreview;
    changed.estimate.cameras[0].events = 300;
    server.next = [ok(changed, 201)];
    expect(await flow.apply()).toMatchObject({ kind: 'ask', again: true });
    expect(server.previews).toHaveLength(2);
  });

  it('a 412 on the estimate reads the item and estimates once more on it when the row’s field didn’t move', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    server.item = { version: 5, value: { ...server.item.value, name: 'Porch' } };
    const step = await flow.estimate();
    expect(step.kind).toBe('ask');
    expect(server.previews.map((body) => (body as { version: number }).version)).toEqual([4, 5]);
    expect((server.previews[1] as { value: Camera }).value.name).toBe('Porch');
  });

  it('a 412 whose item changed the same field is the row’s conflict, and nothing more is estimated', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    server.item = { version: 5, value: { ...server.item.value, settings: { main: [{ key: 'max_age_us', value: 60 * 86_400_000_000 }], sub: [] } } };
    const step = await flow.estimate();
    expect(step).toMatchObject({ kind: 'outcome', outcome: { kind: 'conflict', moved: ['settings.main.max_age_us'] } });
    expect(server.previews).toHaveLength(1);
    expect(server.applies).toEqual([]);
  });

  it('a 429 from the estimate says the server is busy and never saves', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    server.next = [refused(429, 'rate_limited')];
    const { flow } = keepFor(server, 14);
    expect(await flow.estimate()).toEqual({ kind: 'busy' });
    expect(server.applies).toEqual([]);
    expect(server.puts).toEqual([]);
    // Try Again estimates again.
    expect((await flow.estimate()).kind).toBe('ask');
  });

  it('a preset reassignment that shortens retention asks with the estimate', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const target = { kind: 'camera', id: CAMERA } as const;
    const writer = new ItemWriter<unknown>(server.adapter(), context, { ...server.item });
    const change = presetChange(PRESET) as unknown as import('../src/ui/settings/engine').Change<unknown>;
    const flow = new RetentionFlow(server, context, itemPlan(target, writer, writer.begin(), change, policyFields(target)));
    expect((await flow.estimate()).kind).toBe('ask');
    expect(server.previews[0]).toMatchObject({ kind: 'camera', value: { template_id: PRESET } });
  });

  it('the sheet’s words: hours, days, the same days and events', () => {
    const lines = estimateLines({
      at_us: Date.UTC(2026, 11, 17) * 1000, incomplete: [],
      cameras: [{
        camera_id: CAMERA, events: 412, streams: [
          { stream: 'main', recorded_us: 192 * 3_600_000_000, bytes: 1, first_us: Date.UTC(2026, 10, 16, 12) * 1000, last_us: Date.UTC(2026, 11, 1, 12) * 1000 },
          { stream: 'sub', recorded_us: 190 * 3_600_000_000, bytes: 1, first_us: Date.UTC(2026, 10, 16, 13) * 1000, last_us: Date.UTC(2026, 11, 1, 11) * 1000 },
        ],
      }],
    }, 'UTC');
    expect(lines).toEqual([{ cameraId: CAMERA, lines: [
      'Main stream: about 192 hours of footage, 16 Nov – 1 Dec',
      'Sub stream: about 190 hours, the same days',
      'About 412 events, with their pictures',
    ] }]);
    expect(keepWords(14 * 86_400_000_000)).toBe('14 days');
  });
});

describe('an estimate’s own deadline', () => {
  afterEach(() => { vi.useRealTimers(); });

  it('waits 90 s for an estimate before sending it again with its key, and Try Again resumes it with the same key', async () => {
    vi.useFakeTimers();
    const server = new Server(camera({ main: [], sub: [] }));
    const keys: string[] = [];
    let answer: ((result: Result<RetentionPreview>) => void) | null = null;
    // The estimate takes as long as the server needs: it answers only when the test says so.
    server.retentionPreview = (body: RetentionChange, key: string) => {
      server.previews.push(structuredClone(body));
      keys.push(key);
      return new Promise<Result<RetentionPreview>>((resolve) => { answer = resolve; });
    };
    const { flow } = keepFor(server, 14);
    let step: Awaited<ReturnType<typeof flow.estimate>> | null = null;
    void flow.estimate().then((each) => { step = each; });
    // An estimate of about 40 seconds (api.md) is still waited for: no second send, no outcome.
    await vi.advanceTimersByTimeAsync(45_000);
    expect(step).toBeNull();
    expect(keys).toHaveLength(1);
    // After 90 s it is sent once more with the same key, and after 90 s more it is unresolved.
    await vi.advanceTimersByTimeAsync(46_000);
    expect(keys).toHaveLength(2);
    expect(keys[1]).toBe(keys[0]);
    await vi.advanceTimersByTimeAsync(90_000);
    expect(step).toEqual({ kind: 'not-estimated' });
    // Try Again asks about the same estimate, with its key, and gets the server's answer.
    const again = flow.estimate();
    await vi.advanceTimersByTimeAsync(0);
    expect(keys).toHaveLength(3);
    expect(keys[2]).toBe(keys[0]);
    answer!(ok(structuredClone(previewFixture) as RetentionPreview, 201));
    expect((await again).kind).toBe('ask');
  });
});

describe('a dismissed attempt starts nothing more', () => {
  it('a 409 to an apply sent before Cancel ends the attempt: nothing estimated again, nothing asked', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    let release!: () => void;
    server.applyRetention = (id: string) => {
      server.applies.push(id);
      return new Promise<Result<RetentionApplied>>((resolve) => { release = () => resolve(refused(409, 'stale_preview')); });
    };
    const applying = flow.apply();
    await Promise.resolve();
    flow.dismiss();
    release();
    expect(await applying).toEqual({ kind: 'ended' });
    expect(server.previews).toHaveLength(1);
    expect(server.applies).toHaveLength(1);
  });

  it('an estimate made again that says nothing goes never applies by itself once the sheet was closed', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    server.nextApply = [refused(409, 'stale_preview')];
    let release!: () => void;
    server.retentionPreview = (body: RetentionChange) => {
      server.previews.push(structuredClone(body));
      return new Promise<Result<RetentionPreview>>((resolve) => { release = () => resolve(ok(nothing(), 201)); });
    };
    const applying = flow.apply();
    await vi.waitFor(() => expect(server.previews).toHaveLength(2));
    flow.dismiss();
    release();
    expect(await applying).toEqual({ kind: 'ended' });
    expect(server.applies).toEqual([previewFixture.id]);
  });

  it('an apply that lands after Cancel still reports it was made', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow, writer } = keepFor(server, 14);
    await flow.estimate();
    const applying = flow.apply();
    flow.dismiss();
    expect((await applying).kind).toBe('saved');
    expect(writer.item?.version).toBe(5);
  });
});

describe('an attempt is dead once dismissed, and never applies what wasn’t confirmed', () => {
  afterEach(() => { vi.useRealTimers(); });
  const lost: Result<never> = { ok: false, kind: 'network', message: 'The connection dropped.' };

  it('an apply out when Cancel is pressed is never sent again, even with its key, and says what the server has', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    let fail!: () => void;
    server.applyRetention = (id: string) => {
      server.applies.push(id);
      return new Promise<Result<RetentionApplied>>((resolve) => { fail = () => resolve(lost); });
    };
    const applying = flow.apply();
    await vi.waitFor(() => expect(server.applies).toHaveLength(1));
    flow.dismiss();
    // The first request fails before the server took it: no second POST with the same key.
    fail();
    const step = await applying;
    expect(server.applies).toHaveLength(1);
    expect(step).toMatchObject({ kind: 'outcome', outcome: { kind: 'unclear', observed: { version: 4 } } });
  });

  it('an attempt says whether it wrote, so one closed while only its estimate was out has nothing to report', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    let answer!: () => void;
    server.retentionPreview = (body: RetentionChange) => {
      server.previews.push(structuredClone(body));
      return new Promise<Result<RetentionPreview>>((resolve) => { answer = () => resolve(ok(structuredClone(previewFixture) as RetentionPreview, 201)); });
    };
    const estimating = flow.estimate();
    await vi.waitFor(() => expect(server.previews).toHaveLength(1));
    flow.dismiss();
    answer();
    expect(await estimating).toEqual({ kind: 'ended' });
    expect(flow.wrote).toBe(false);
    const other = keepFor(server, 14).flow;
    server.retentionPreview = async (body: RetentionChange) => { server.previews.push(structuredClone(body)); return ok(structuredClone(previewFixture) as RetentionPreview, 201); };
    expect((await other.estimate()).kind).toBe('ask');
    expect(other.wrote).toBe(false);
    expect((await other.apply()).kind).toBe('saved');
    expect(other.wrote).toBe(true);
  });

  it('after a stale preview, a replacement that now deletes nothing asks again rather than applying', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    server.nextApply = [refused(409, 'stale_preview')];
    server.next = [ok(nothing(), 201)];
    expect(await flow.apply()).toMatchObject({ kind: 'ask', again: true, preview: { id: 'p-nothing' } });
    expect(server.applies).toEqual([previewFixture.id]);
    // Confirmed again: applied.
    expect((await flow.apply()).kind).toBe('saved');
    expect(server.applies).toEqual([previewFixture.id, 'p-nothing']);
  });

  it('a replacement that changes nothing the person confirmed (the same effect and figures) is applied', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    server.nextApply = [refused(409, 'stale_preview')];
    const same = structuredClone(previewFixture) as RetentionPreview;
    same.id = 'p-same';
    server.next = [ok(same, 201)];
    expect((await flow.apply()).kind).toBe('saved');
    expect(server.applies).toEqual([previewFixture.id, 'p-same']);
  });

  it('a 412 whose reread fails ends the attempt with a line, and the old body is never sent again', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const target = { kind: 'camera', id: CAMERA } as const;
    const adapter = { ...server.adapter(), read: async () => lost };
    const writer = new ItemWriter<unknown>(adapter, context, { ...server.item });
    const change = setChange<unknown>(target, ['main', 'sub'], 'max_age_us', 14 * 86_400_000_000);
    const flow = new RetentionFlow(server, context, itemPlan(target, writer, writer.begin(), change, policyFields(target)));
    server.item = { version: 5, value: { ...server.item.value, name: 'Porch' } };
    const step = await flow.estimate();
    expect(step).toMatchObject({ kind: 'outcome', outcome: { kind: 'conflict', current: null } });
    expect(server.previews).toHaveLength(1);
    expect(server.applies).toEqual([]);
  });

  it('when the estimate answers, what the change does is worked out again; a different list is estimated and asked again', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    let list = ['Keep footage: 90 days → 30 days'];
    const plan: RetentionPlan<unknown> = {
      propose: () => ({ kind: 'ready', body: retentionChange({ kind: 'camera', id: CAMERA }, server.item.value, server.item.version), effect: JSON.stringify(list), shows: list }),
      refresh: async () => null,
      applied: () => {},
      unclear: async () => ({ kind: 'unclear', observed: null }),
    };
    server.retentionPreview = async (body: RetentionChange) => {
      server.previews.push(structuredClone(body));
      // The preset itself changes to one day while the first estimate is out.
      if (server.previews.length === 1) list = ['Keep footage: 90 days → 1 day'];
      return ok(nothing(), 201);
    };
    const flow = new RetentionFlow(server, context, plan, JSON.stringify(list));
    const step = await flow.estimate();
    expect(server.previews).toHaveLength(2);
    expect(step).toMatchObject({ kind: 'ask', again: true, shows: ['Keep footage: 90 days → 1 day'] });
    expect(server.applies).toEqual([]);
  });

  it('Try Again resumes with the same key only while the proposal is the one sent; otherwise a new estimate with a new key', async () => {
    vi.useFakeTimers();
    const server = new Server(camera({ main: [], sub: [] }));
    const keys: string[] = [];
    const answers: ((result: Result<RetentionPreview>) => void)[] = [];
    server.retentionPreview = (body: RetentionChange, key: string) => {
      server.previews.push(structuredClone(body));
      keys.push(key);
      return new Promise<Result<RetentionPreview>>((resolve) => { answers.push(resolve); });
    };
    const { flow, writer } = keepFor(server, 14);
    const first = flow.estimate();
    await vi.advanceTimersByTimeAsync(181_000);
    expect(await first).toEqual({ kind: 'not-estimated' });
    expect(keys).toHaveLength(2);
    // The camera was renamed meanwhile: the proposal is no longer the body sent, so Try Again doesn't resume that one.
    writer.observe({ version: 5, value: { ...server.item.value, name: 'Porch' } });
    server.item = { version: 5, value: { ...server.item.value, name: 'Porch' } };
    const again = flow.estimate();
    await vi.advanceTimersByTimeAsync(0);
    expect(keys).toHaveLength(3);
    expect(keys[2]).not.toBe(keys[0]);
    expect((server.previews[2] as { version: number }).version).toBe(5);
    answers[2](ok(structuredClone(previewFixture) as RetentionPreview, 201));
    expect(await again).toMatchObject({ kind: 'ask', again: true });
  });

  it('a resumed estimate whose row value moved meanwhile is the row’s conflict, and nothing is sent', async () => {
    vi.useFakeTimers();
    const server = new Server(camera({ main: [], sub: [] }));
    const keys: string[] = [];
    server.retentionPreview = (body: RetentionChange, key: string) => {
      server.previews.push(structuredClone(body));
      keys.push(key);
      return new Promise<Result<RetentionPreview>>(() => {});
    };
    const { flow, writer } = keepFor(server, 14);
    const first = flow.estimate();
    await vi.advanceTimersByTimeAsync(181_000);
    expect(await first).toEqual({ kind: 'not-estimated' });
    writer.observe({ version: 5, value: { ...server.item.value, settings: { main: [{ key: 'max_age_us', value: 60 * 86_400_000_000 }], sub: [] } } });
    expect(await flow.estimate()).toMatchObject({ kind: 'outcome', outcome: { kind: 'conflict' } });
    expect(keys).toHaveLength(2);
  });

  it('“asked again” survives the replacement estimate timing out', async () => {
    vi.useFakeTimers();
    const server = new Server(camera({ main: [], sub: [] }));
    const { flow } = keepFor(server, 14);
    expect((await flow.estimate()).kind).toBe('ask');
    server.nextApply = [refused(409, 'stale_preview')];
    const answers: ((result: Result<RetentionPreview>) => void)[] = [];
    server.retentionPreview = (body: RetentionChange) => {
      server.previews.push(structuredClone(body));
      return new Promise<Result<RetentionPreview>>((resolve) => { answers.push(resolve); });
    };
    const applying = flow.apply();
    await vi.advanceTimersByTimeAsync(181_000);
    expect(await applying).toEqual({ kind: 'not-estimated' });
    const again = flow.estimate();
    await vi.advanceTimersByTimeAsync(0);
    const changed = structuredClone(previewFixture) as RetentionPreview;
    changed.estimate.cameras[0].events = 300;
    answers.at(-1)!(ok(changed, 201));
    expect(await again).toMatchObject({ kind: 'ask', again: true });
  });
});

describe('stream-specific words', () => {
  const names = (id: unknown) => (id === LOCATION ? 'Disk One' : id === 'footage-2' ? 'Footage 2' : id === 'green' ? 'Disk Two' : 'Nowhere');
  const cameraNames = (id: string) => (id === CAMERA ? 'Front porch' : 'Barn');

  it('Change Location names each stream’s origin when they differ, to one destination', () => {
    const mixed = [{ cameraId: CAMERA, streams: [{ stream: 'main', from: LOCATION, to: 'green' }, { stream: 'sub', from: 'footage-2', to: 'green' }] }] as const;
    expect(moveSheet(mixed, true, cameraNames, names)).toEqual({
      title: 'Record Front porch to Disk Two?',
      text: [
        'Main stream from Disk One, sub stream from Footage 2, to Disk Two.',
        'New footage goes there. Footage already recorded stays where it is and plays as before. Recording restarts, leaving a short gap.',
      ],
    });
    // Two cameras: each says where its streams leave from.
    const two = [mixed[0], { cameraId: 'b', streams: [{ stream: 'sub', from: LOCATION, to: 'green' }] }] as const;
    expect(moveSheet(two, false, cameraNames, names)).toEqual({
      title: 'Record 2 cameras to Disk Two?',
      text: [
        'Front porch: main stream from Disk One, sub stream from Footage 2.', 'Barn’s sub stream: from Disk One.',
        'New footage goes to Disk Two. Footage already recorded stays where it is and plays as before. Recording restarts, leaving a short gap.',
      ],
    });
  });

  it('a Record conflict names the stream that moved when the combined words would read as the change wanted', () => {
    const defaults = fixtureDefaults();
    const at = (main: string, sub: string): Layers => ({ defaults, preset: null, camera: camera({ main: [{ key: 'mode', value: main }], sub: [{ key: 'mode', value: sub }] }) });
    const sub = [leafKeyOf('sub', 'mode')];
    // Main around events, sub all the time; Both around events chosen, while only sub changed to around events elsewhere.
    expect(recordWords(at('incidents', 'incidents'), sub, 'both around events')).toBe('around events on the sub stream');
    // The combined words differ from what was wanted: they say it.
    expect(recordWords(at('incidents', 'off'), sub, 'both around events')).toBe('main around events, no sub');
    // Both streams moved: the combined words.
    expect(recordWords(at('incidents', 'incidents'), [leafKeyOf('main', 'mode'), ...sub], 'both around events')).toBe('both around events');
  });
});

describe('exclusive() is safe by construction', () => {
  it('a queued section never starts after its writer’s lifetime ended, even behind one that never finishes', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const life = new Lifetime();
    const writer = new ItemWriter<unknown>(server.adapter(), { ...context, lifetime: () => life }, { ...server.item });
    // The first section waits for an answer that never comes (a confirmation left open).
    void writer.exclusive(() => new Promise<never>(() => {}));
    const started: string[] = [];
    const queued = writer.exclusive(async () => { started.push('second'); return 'ran' as const; });
    life.end();
    expect(await queued).toEqual({ kind: 'stopped' });
    expect(started).toEqual([]);
    // A section asked for after the end never starts either.
    expect(await writer.exclusive(async () => { started.push('third'); return 'ran' as const; })).toEqual({ kind: 'stopped' });
    expect(started).toEqual([]);
  });

  it('the section is handed the item to read and observe, never save or remove, so it can’t queue a write behind itself', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    const writer = new ItemWriter<unknown>(server.adapter(), context, { ...server.item });
    const seen = await writer.exclusive(async (item) => {
      expect('save' in item).toBe(false);
      expect('remove' in item).toBe(false);
      expect('exclusive' in item).toBe(false);
      item.observe({ version: 9, value: server.item.value });
      return { version: item.item?.version, baseline: item.begin().version };
    });
    expect(seen).toEqual({ version: 9, baseline: 9 });
    expect(writer.item?.version).toBe(9);
  });
});

describe('rows show the right stream and source', () => {
  const defaults = fixtureDefaults();
  const target = { kind: 'camera', id: CAMERA } as const;
  const words = (value: unknown) => `${Number(value) / 1_000_000} s`;

  it('a simple row’s source is the main stream’s, whose value it shows, whatever sub’s is', () => {
    // Sub has its own value, main the default: the row shows main's 10 s beside "Default", not sub's "Own value".
    const differing: Layers = { defaults, preset: null, camera: camera({ main: [], sub: [{ key: 'post_roll_us', value: 8_000_000 }] }) };
    expect(rowValue(differing, target, null, 'post_roll_us')).toMatchObject({ value: 10_000_000, differs: true, source: { source: 'server', value: 10_000_000 } });
    // The same value on both streams, sub's its own: still main's source.
    const same: Layers = { defaults, preset: null, camera: camera({ main: [], sub: [{ key: 'post_roll_us', value: 10_000_000 }] }) };
    expect(rowValue(same, target, null, 'post_roll_us')).toMatchObject({ value: 10_000_000, differs: false, source: { source: 'server' } });
    // Main's own value: "Own value".
    const own: Layers = { defaults, preset: null, camera: camera({ main: [{ key: 'post_roll_us', value: 8_000_000 }], sub: [] }) };
    expect(rowValue(own, target, null, 'post_roll_us').source).toMatchObject({ source: 'camera', value: 8_000_000 });
    // One stream's row: that stream's.
    expect(rowValue(differing, target, 'sub', 'post_roll_us')).toMatchObject({ value: 8_000_000, differs: false, source: { source: 'camera' } });
  });

  it('a conflict on a row that writes both streams names the stream that moved', () => {
    const layers = (main: number, sub: number): Layers => ({ defaults, preset: null, camera: camera({ main: [{ key: 'pre_roll_us', value: main }], sub: [{ key: 'pre_roll_us', value: sub }] }) });
    const both = ['settings.main.pre_roll_us', 'settings.sub.pre_roll_us'];
    expect(both).toEqual([leafKeyOf('main', 'pre_roll_us'), leafKeyOf('sub', 'pre_roll_us')]);
    expect(conflictWords(layers(5_000_000, 8_000_000), 'pre_roll_us', [both[1]], words)).toBe('8 s on the sub stream');
    expect(conflictWords(layers(3_000_000, 5_000_000), 'pre_roll_us', [both[0]], words)).toBe('3 s on the main stream');
    expect(conflictWords(layers(4_000_000, 4_000_000), 'pre_roll_us', both, words)).toBe('4 s');
    expect(conflictWords(layers(3_000_000, 8_000_000), 'pre_roll_us', both, words)).toBe('3 s on the main stream and 8 s on the sub stream');
    // Nothing known to have moved (a 412 whose read failed): the main stream's value, as the row shows it.
    expect(conflictWords(layers(5_000_000, 5_000_000), 'pre_roll_us', [], words)).toBe('5 s');
  });

  it('a conflict line on a two-stream row says the stream that moved and offers Change to… with the value chosen', () => {
    const at = (main: number, sub: number): Layers => ({ defaults, preset: null, camera: camera({ main: [{ key: 'pre_roll_us', value: main }], sub: [{ key: 'pre_roll_us', value: sub }] }) });
    const now = at(5_000_000, 8_000_000);
    const wanted = at(9_000_000, 9_000_000).camera!;
    const say = (value: Camera) => words(resolve({ defaults, preset: null, camera: value }, 'main', 'pre_roll_us').value);
    const theirs = (value: Camera, moved: readonly string[]) => conflictWords({ defaults, preset: null, camera: value }, 'pre_roll_us', moved, words);
    const outcome = { kind: 'conflict', current: { version: 3, value: now.camera! }, wanted, moved: ['settings.sub.pre_roll_us'] } as const;
    expect(outcomeLine(outcome, { say: outcomeWords(outcome, say, theirs), shown: now.camera! })).toEqual({
      tone: 'slow', text: 'Changed on another device a moment ago, to 8 s on the sub stream, so your change to 9 s wasn’t made.',
      action: { label: 'Change to 9 s', kind: 'change-to' },
    });
    // Without `theirs` (one stream's row) or for another outcome, `say` alone.
    expect(outcomeLine(outcome, { say: outcomeWords(outcome, say), shown: now.camera! })?.text).toContain('to 5 s, so your change');
  });
});

describe('a sheet asks again when what it listed changed', () => {
  it('asks, marked again, even when nothing goes, when what the change does isn’t what the attempt was made with; applies once confirmed', async () => {
    const server = new Server(camera({ main: [], sub: [] }));
    server.next = [ok(nothing(), 201)];
    const target = { kind: 'camera', id: CAMERA } as const;
    const writer = new ItemWriter<unknown>(server.adapter(), context, { ...server.item });
    const baseline = writer.begin();
    const plan = itemPlan(target, writer, baseline, setChange<unknown>(target, ['main', 'sub'], 'max_age_us', 86_400_000_000), policyFields(target), () => 'listed now');
    const flow = new RetentionFlow(server, context, plan, 'listed when pressed');
    const step = await flow.estimate();
    expect(step).toMatchObject({ kind: 'ask', again: true });
    expect(server.applies).toEqual([]);
    // Confirmed with the new list: applied.
    expect((await flow.apply()).kind).toBe('saved');
    expect(server.applies).toEqual(['p-nothing']);
  });
});

describe('Copy’s attempt', () => {
  const defaults = fixtureDefaults();
  const values = (source: Camera, target: Camera) => ({ defaults, presets: new Map<string, Template>(), cameras: new Map([[CAMERA, source], ['b', target]]) });
  const source = camera({ main: [{ key: 'pre_roll_us', value: 7_000_000 }], sub: [] });
  const target = camera({ main: [], sub: [] });

  it('changes with the source’s values in the sections copied, a target’s state, or with Recording a target’s modes', () => {
    const before = copyEffect(CAMERA, ['recording'], ['b'], values(source, target));
    // Renamed, or a value in a section not copied: the same copy.
    expect(copyEffect(CAMERA, ['recording'], ['b'], values({ ...source, name: 'Porch' }, target))).toBe(before);
    expect(copyEffect(CAMERA, ['recording'], ['b'], values({ ...source, settings: { ...source.settings, sub: [{ key: 'max_age_us', value: 86_400_000_000 }] } }, target))).toBe(before);
    // A value it copies, a target's state, a target's mode: another copy.
    expect(copyEffect(CAMERA, ['recording'], ['b'], values({ ...source, settings: { main: [{ key: 'pre_roll_us', value: 3_000_000 }], sub: [] } }, target))).not.toBe(before);
    expect(copyEffect(CAMERA, ['recording'], ['b'], values(source, { ...target, state: 'disabled' }))).not.toBe(before);
    expect(copyEffect(CAMERA, ['recording'], ['b'], values(source, { ...target, settings: { main: [{ key: 'mode', value: 'off' }], sub: [] } }))).not.toBe(before);
    expect(copyEffect(CAMERA, ['retention'], ['b'], values({ ...source, settings: { main: [], sub: [{ key: 'max_age_us', value: 86_400_000_000 }] } }, target)))
      .not.toBe(copyEffect(CAMERA, ['retention'], ['b'], values(source, target)));
  });

  it('includes timed_stills in Recording copy effects and section keys', () => {
    expect(SECTION_KEYS.recording).toContain('timed_stills');
    const off = copyEffect(CAMERA, ['recording'], ['b'], values(source, target));
    const on = copyEffect(CAMERA, ['recording'], ['b'], values({
      ...source,
      settings: { main: [...source.settings.main, { key: 'timed_stills', value: { every_s: 30 } }], sub: [] },
    }, target));
    expect(on).not.toBe(off);
  });
});

describe('Full-size stills in recording settings', () => {
  const defaults = fixtureDefaults();

  it('offers Off, Every 10 seconds, Every 30 seconds and Every 60 seconds, defaulting to Off', () => {
    expect(TIMED_STILLS_CHOICES).toEqual([0, 10, 30, 60]);
    expect(timedStillsEvery(null)).toBe(0);
    expect(timedStillsEvery(undefined)).toBe(0);
    expect(timedStillsEvery({ every_s: 0 })).toBe(0);
    expect(timedStillsEvery({ every_s: 10 })).toBe(10);
    expect(timedStillsEvery({ every_s: 30 })).toBe(30);
    expect(timedStillsEvery({ every_s: 60 })).toBe(60);
    expect(timedStillsWords(null)).toBe('Off');
    expect(timedStillsWords({ every_s: 0 })).toBe('Off');
    expect(timedStillsWords({ every_s: 10 })).toBe('Every 10 seconds');
    expect(timedStillsWords({ every_s: 30 })).toBe('Every 30 seconds');
    expect(timedStillsWords({ every_s: 60 })).toBe('Every 60 seconds');
  });

  it('estimates daily space from the 300 KB fallback below 20 stills and from measured stills at 20 or more', () => {
    expect(TIMED_STILL_BYTES).toBe(300_000);
    expect(TIMED_STILLS_MEASURE_MIN).toBe(20);
    expect(timedStillsPerDay(10)).toBe('about 2.6 GB a day');
    expect(timedStillsPerDay(30)).toBe('about 864 MB a day');
    expect(timedStillsPerDay(60)).toBe('about 432 MB a day');
    expect(timedStillsPerDay(0)).toBeNull();
    // Near 1 GB rounds to 1 GB rather than 1000 MB.
    expect(timedStillsPerDay(30, 347_222)).toBe('about 1 GB a day');

    // The mean of nine 4K cameras (318,516 bytes).
    expect(timedStillsPerDay(30, 318_516)).toBe('about 917 MB a day');
    expect(timedStillsPerDay(10, 318_516)).toBe('about 2.8 GB a day');

    expect(timedStillsHelp(0, false)).not.toContain('a day');
    expect(timedStillsHelp(10, false)).toBe('Full-size pictures from the main stream on a timer. About 2.6 GB a day; real scenes vary.');
    expect(timedStillsHelp(30, true)).toBe('Full-size pictures from the main stream on a timer. About 864 MB a day for each camera; real scenes vary.');
    expect(timedStillsHelp(60, true)).toBe('Full-size pictures from the main stream on a timer. About 432 MB a day for each camera; real scenes vary.');

    // Fallback when missing, below 20 stills, or zero bytes.
    expect(timedStillsEstimate(undefined)).toEqual({ bytesPerStill: 300_000, measured: false });
    expect(timedStillsEstimate({ count: 19, bytes: 19 * 200_000 })).toEqual({ bytesPerStill: 300_000, measured: false });
    expect(timedStillsEstimate({ count: 25, bytes: 0 })).toEqual({ bytesPerStill: 300_000, measured: false });

    // Measured at 20 or more stills: camera vs defaults/preset wording.
    const measured = timedStillsEstimate({ count: 20, bytes: 20 * 318_516 });
    expect(measured).toEqual({ bytesPerStill: 318_516, measured: true });
    expect(timedStillsHelp(30, false, measured)).toBe('Full-size pictures from the main stream on a timer. About 917 MB a day, from this camera’s stills.');
    expect(timedStillsHelp(30, true, measured)).toBe('Full-size pictures from the main stream on a timer. About 917 MB a day for each camera, from the stills kept so far.');

    // Camera row uses only that camera's entry; defaults and presets sum across all cameras.
    const other = '11111111-1111-4111-8111-111111111111';
    const under20Total = [
      { camera_id: CAMERA, count: 10, bytes: 10 * 200_000, newest_us: null, skipped: 0 },
      { camera_id: other, count: 9, bytes: 9 * 400_000, newest_us: null, skipped: 0 },
    ];
    expect(timedStillsEstimateFor('defaults', undefined, under20Total)).toEqual({ bytesPerStill: 300_000, measured: false });
    expect(timedStillsEstimateFor('preset', undefined, under20Total)).toEqual({ bytesPerStill: 300_000, measured: false });

    const mixedTotal = [
      { camera_id: CAMERA, count: 10, bytes: 10 * 200_000, newest_us: null, skipped: 0 },
      { camera_id: other, count: 10, bytes: 10 * 400_000, newest_us: null, skipped: 0 },
    ];
    expect(timedStillsEstimateFor('camera', mixedTotal[0], mixedTotal)).toEqual({ bytesPerStill: 300_000, measured: false });
    expect(timedStillsEstimateFor('camera', undefined, mixedTotal)).toEqual({ bytesPerStill: 300_000, measured: false });
    expect(timedStillsEstimateFor('defaults', undefined, mixedTotal)).toEqual({ bytesPerStill: 300_000, measured: true });
    expect(timedStillsEstimateFor('preset', undefined, mixedTotal)).toEqual({ bytesPerStill: 300_000, measured: true });

    const heavyTotal = [
      { camera_id: CAMERA, count: 20, bytes: 20 * 200_000, newest_us: null, skipped: 0 },
      { camera_id: other, count: 20, bytes: 20 * 500_000, newest_us: null, skipped: 0 },
    ];
    expect(timedStillsEstimateFor('camera', heavyTotal[0], heavyTotal)).toEqual({ bytesPerStill: 200_000, measured: true });
    expect(timedStillsEstimateFor('defaults', undefined, heavyTotal)).toEqual({ bytesPerStill: 350_000, measured: true });
    expect(timedStillsEstimateFor('preset', undefined, heavyTotal)).toEqual({ bytesPerStill: 350_000, measured: true });
  });

  it('resolves timed_stills on main stream only across defaults, preset and camera, with Use default and patches', () => {
    const withDefault: Profiles = { main: [...defaults.main, { key: 'timed_stills', value: { every_s: 60 } }], sub: defaults.sub };
    const withPreset: Template = { ...preset, settings: { main: [...preset.settings.main, { key: 'timed_stills', value: { every_s: 30 } }], sub: [] } };
    const own = camera({ main: [{ key: 'timed_stills', value: { every_s: 10 } }], sub: [] }, PRESET);
    const target = { kind: 'camera', id: CAMERA } as const;
    const name = () => 'Incident main';

    // Camera own value wins, never shows sub differs.
    const ownRow = rowValue({ defaults: withDefault, preset: { id: PRESET, value: withPreset }, camera: own }, target, null, 'timed_stills');
    expect(ownRow).toEqual({ value: { every_s: 10 }, differs: false, source: { value: { every_s: 10 }, source: 'camera' } });
    expect(sourceWords(target, ownRow.source, name)).toEqual({ own: true, text: 'Own value' });
    expect(hasOwnRecording(own)).toBe(true);
    expect(ownSummary(own, () => 'Footage')).toBe('Full-size stills: every 10 seconds');
    expect(presetSummary(withPreset, () => 'Footage')).toContain('Full-size stills every 30 seconds');

    // Patch writes { every_s } to main stream only (never sub), on camera, preset and defaults.
    for (const every of [0, 10, 30, 60] as const) {
      const camPatch = setChange<Camera>(target, ['main'], 'timed_stills', { every_s: every });
      expect(camPatch.fields).toEqual(['settings.main.timed_stills']);
      const camAfter = camPatch.apply(camera({ main: [], sub: [] }));
      expect(camAfter.settings.main).toEqual([{ key: 'timed_stills', value: { every_s: every } }]);
      expect(camAfter.settings.sub).toEqual([]);

      const presetPatch = setChange<Template>({ kind: 'preset', id: PRESET }, ['main'], 'timed_stills', { every_s: every });
      expect(presetPatch.fields).toEqual(['settings.main.timed_stills']);
      const presetAfter = presetPatch.apply({ name: 'Test', settings: { main: [], sub: [] } });
      expect(presetAfter.settings.main).toEqual([{ key: 'timed_stills', value: { every_s: every } }]);
      expect(presetAfter.settings.sub).toEqual([]);

      const defPatch = setChange<Profiles>({ kind: 'defaults' }, ['main'], 'timed_stills', { every_s: every });
      expect(defPatch.fields).toEqual(['settings.main.timed_stills']);
      const defAfter = defPatch.apply(defaults);
      expect(defAfter.main.find((leaf) => leaf.key === 'timed_stills')).toEqual({ key: 'timed_stills', value: { every_s: every } });
      expect(defAfter.sub.find((leaf) => leaf.key === 'timed_stills')).toBeUndefined();
    }

    // Use default removes the camera's own value and falls back to the preset, then to defaults.
    const resetCam = useDefaultChange<Camera>(target, ['main'], ['timed_stills']).apply(own);
    expect(resetCam.settings.main).toEqual([]);
    const fromPreset = rowValue({ defaults: withDefault, preset: { id: PRESET, value: withPreset }, camera: resetCam }, target, null, 'timed_stills');
    expect(fromPreset).toEqual({ value: { every_s: 30 }, differs: false, source: { value: { every_s: 30 }, source: 'template', presetId: PRESET } });
    expect(sourceWords(target, fromPreset.source, name)).toEqual({ own: false, text: 'From Incident main' });

    const resetPreset = useDefaultChange<Template>({ kind: 'preset', id: PRESET }, ['main'], ['timed_stills']).apply(withPreset);
    const fromDefault = rowValue({ defaults: withDefault, preset: { id: PRESET, value: resetPreset }, camera: resetCam }, target, null, 'timed_stills');
    expect(fromDefault).toEqual({ value: { every_s: 60 }, differs: false, source: { value: { every_s: 60 }, source: 'server' } });
    expect(sourceWords(target, fromDefault.source, name)).toEqual({ own: false, text: 'Default' });
  });

  it('formats per-camera timed-stills figures from /status and shows skipped only above zero', () => {
    const nowMs = Date.UTC(2026, 11, 15, 14, 35, 0);
    const newestUs = Date.UTC(2026, 11, 15, 14, 32, 0) * 1000;
    expect(timedStillsCameraFigures(undefined, nowMs, 'UTC')).toBeNull();
    expect(timedStillsCameraFigures({ camera_id: CAMERA, count: 0, bytes: 0, newest_us: null, skipped: 0 }, nowMs, 'UTC')).toBeNull();
    expect(timedStillsCameraFigures({ camera_id: CAMERA, count: 120, bytes: 6_000_000, newest_us: newestUs, skipped: 0 }, nowMs, 'UTC')).toEqual({
      stored: '120 stills · 6 MB · newest 14:32',
      skipped: null,
    });
    expect(timedStillsCameraFigures({ camera_id: CAMERA, count: 1, bytes: 36_000, newest_us: newestUs, skipped: 12 }, nowMs, 'UTC')).toEqual({
      stored: '1 still · 36 kB · newest 14:32',
      skipped: '12 stills skipped',
    });
    expect(timedStillsCameraFigures({ camera_id: CAMERA, count: 0, bytes: 0, newest_us: null, skipped: 1 }, nowMs, 'UTC')).toEqual({
      stored: null,
      skipped: '1 still skipped',
    });
  });

  it('formats newest against the current /status reply time across midnight so a new-day still shows only its time', () => {
    const initialLoadUs = Date.UTC(2026, 11, 15, 23, 55, 0) * 1000;
    const afterMidnightStatus = { at_us: Date.UTC(2026, 11, 16, 0, 6, 0) * 1000 };
    const newDayStillUs = Date.UTC(2026, 11, 16, 0, 5, 0) * 1000;
    const entry = { camera_id: CAMERA, count: 5, bytes: 180_000, newest_us: newDayStillUs, skipped: 0 };

    // Against the initial load time before midnight, a Day 2 still would carry a date prefix;
    // against the new /status reply's at_us after midnight, it shows only its time.
    const staleFigures = timedStillsCameraFigures(entry, initialLoadUs / 1000, 'UTC');
    expect(staleFigures?.stored).toBe('5 stills · 180 kB · newest 16 Dec 00:05');

    const nowMs = timedStillsStatusNowMs(afterMidnightStatus, initialLoadUs);
    expect(nowMs).toBe(Date.UTC(2026, 11, 16, 0, 6, 0));
    expect(timedStillsCameraFigures(entry, nowMs, 'UTC')).toEqual({
      stored: '5 stills · 180 kB · newest 00:05',
      skipped: null,
    });
    expect(timedStillsStatusNowMs(null, initialLoadUs)).toBe(initialLoadUs / 1000);
  });
});
