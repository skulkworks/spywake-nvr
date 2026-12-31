// The shared analysis write adapter against
// a fake server holding the API's fixtures, through the settings writer. Sources from the fixture effective view; the
// mixed-source Stills row; leaving Off in one PUT; interleaved edits from Detection and Storage to /analysis; a 412;
// the detector's models and what it is doing now.
import { describe, expect, it } from 'vitest';
import analysisFixture from '../../crates/sw-api/fixtures/analysis.json';
import cameraAnalysisFixture from '../../crates/sw-api/fixtures/camera-analysis.json';
import effectiveFixture from '../../crates/sw-api/fixtures/effective-analysis.json';
import type {
  AnalysisSettings, ApiError, CameraAnalysis, CameraAnalysisValues, EffectiveAnalysis, Health, Item_for_AnalysisSettings, Item_for_CameraAnalysis,
  PutAnalysisSettings, PutCameraAnalysis,
} from '../src/lib/sw/api';
import type { AnalysisField, Result } from '../src/lib/sw/control';
import { AnalysisEditor, analysisLine, reviewWords } from '../src/ui/settings/analysis-editor';
import {
  analysisAdapter, analysisPut, cameraAnalysisAdapter, rowFigures, defaultsChange, modelChange, ownChange, resolveEffective,
  adoptedDefaults, readAdopted, stillsSpaceChange, TIMED_CAP, timedStillsSpaceChange, useDefaultChange, useDefaultsChange, type AnalysisClient,
} from '../src/ui/settings/analysis-writes';
import {
  aspectValid, chosenModel, computeOf, COMPUTES, DETAIL_TILES, detailTiles, detailTilesLabel, detectionAttention, detectorNow, modelChoices, modelLine, modelName, ownWords, percentRange, percentText, percentValue, resetWords, ROW_TITLES, runningModel, runsOn, scheduleChoices, THRESHOLD_RANGE,
  valueWords, sourceOf, stillsChoice, stillsPatch, RecordEdit, recordDepends, recordChips, recordClassWords, recordPress, recordWords, rowKeys, BUILTIN_CLASSES,
  STILLS_KEYS, stillsPerDay, stillsSourceLine, unknownOverrides, unknownWords,
} from '../src/ui/settings/detection';
import { canDetectItself, ownDetectionLine } from '../src/ui/settings/own-detection';
import { ItemWriter, type EngineContext } from '../src/ui/settings/engine';
import { CHANGED_WHILE_EDITING, REASONS } from '../src/ui/settings/lines';
import { AnalysisCheck } from '../src/ui/settings/detection-item';

/**
 * Whether a detection of `code` starts a recording under `record` (the server's rule, `RecordClasses::records`): any
 * for null; otherwise when the code or its class is listed, or it is a top-level class whose no-kind code is.
 */
function recordsClass(record: readonly number[] | null | undefined, code: number): boolean {
  if (record === null || record === undefined) return true;
  return record.includes(code) || (code >= 100 && record.includes(Math.floor(code / 100)))
    || (code > 0 && code < 100 && record.includes(code * 100));
}

const CAMERA = effectiveFixture.camera_id;
const effective = effectiveFixture as EffectiveAnalysis;
const ok = <T>(value: T): Result<T> => ({ ok: true, value, headers: new Headers(), status: 200 });
const stale = (version: number): Result<never> => {
  const error: ApiError = { code: 'stale_version', message: 'Changed.', current_version: version };
  return { ok: false, kind: 'api', code: 'stale_version', error, status: 412 };
};

/** A gate a test opens: requests wait at it until `open()`. */
function gate() {
  let open!: () => void;
  const opened = new Promise<void>((done) => { open = done; });
  return { opened, open };
}

/**
 * The server's two analysis items, from the fixtures, applying PUTs as the server does: If-Match, `models` refused,
 * and the stills fields written only with the opt-in (without it the stored values stay whatever the body says).
 */
class Server implements AnalysisClient {
  analysis_: { version: number; value: AnalysisSettings } = structuredClone(analysisFixture) as { version: number; value: AnalysisSettings };
  own: { version: number; value: CameraAnalysis } = { version: 2, value: { schedule: 'gate', preview_every_us: 30_000_000 } };
  readonly analysisPuts: { body: PutAnalysisSettings; preview: boolean; match: string }[] = [];
  readonly ownPuts: { body: PutCameraAnalysis; preview: boolean; match: string }[] = [];
  /** When set, the next PUT to /analysis waits for it before it is applied. */
  hold: Promise<void> | null = null;
  /** When set, the next PUT to a camera's analysis is applied and its answer lost. */
  lose = false;

  analysis = async (): Promise<Result<Item_for_AnalysisSettings>> => ok({ id: analysisFixture.id, ...structuredClone(this.analysis_) });
  putAnalysis = async (body: PutAnalysisSettings, match: string, fields: readonly AnalysisField[]): Promise<Result<Item_for_AnalysisSettings>> => {
    const preview = fields.includes('preview');
    this.analysisPuts.push({ body: structuredClone(body), preview, match });
    const held = this.hold;
    this.hold = null;
    if (held) await held;
    if ('models' in body) throw new Error('A PUT carried the installed models.');
    if (match !== `"${this.analysis_.version}"`) return stale(this.analysis_.version);
    const stored = this.analysis_.value;
    const defaults = { ...body.defaults, preview_every_us: preview ? body.defaults.preview_every_us : stored.defaults.preview_every_us };
    if (fields.includes('record_classes')) defaults.record_classes = body.defaults.record_classes ?? null;
    else if ('record_classes' in stored.defaults) defaults.record_classes = stored.defaults.record_classes;
    else delete defaults.record_classes;
    // Every member the body carries is stored (a member this client doesn't know included), as a newer server would.
    this.analysis_ = {
      version: this.analysis_.version + 1,
      value: { ...stored, ...body, detector: body.detector, defaults, preview_max_bytes: preview ? body.preview_max_bytes : stored.preview_max_bytes },
    };
    return this.analysis();
  };
  cameraAnalysis = async (): Promise<Result<Item_for_CameraAnalysis>> => ok({ id: CAMERA, ...structuredClone(this.own) });
  putCameraAnalysis = async (_id: string, body: PutCameraAnalysis, match: string, fields: readonly AnalysisField[]): Promise<Result<Item_for_CameraAnalysis>> => {
    const preview = fields.includes('preview');
    this.ownPuts.push({ body: structuredClone(body), preview, match });
    if (match !== `"${this.own.version}"`) return stale(this.own.version);
    const value: CameraAnalysis = { ...body };
    if (!preview && 'preview_every_us' in this.own.value) value.preview_every_us = this.own.value.preview_every_us;
    if (!preview && !('preview_every_us' in this.own.value)) delete value.preview_every_us;
    if (!fields.includes('record_classes')) {
      if ('record_classes' in this.own.value) value.record_classes = this.own.value.record_classes;
      else delete value.record_classes;
    }
    this.own = { version: this.own.version + 1, value };
    if (this.lose) {
      this.lose = false;
      return { ok: false, kind: 'network', message: 'The answer was lost.' };
    }
    return this.cameraAnalysis();
  };
}

const context: EngineContext = { connected: () => true };
const analysisWriter = (server: Server) =>
  new ItemWriter(analysisAdapter(server, () => null, () => false), context, { version: server.analysis_.version, value: server.analysis_.value });
const ownWriter = (server: Server) =>
  new ItemWriter(cameraAnalysisAdapter(server, CAMERA, () => null), context, { version: server.own.version, value: server.own.value });

describe('sources from the fixture effective view', () => {
  it('a row is the camera’s own value where the view says camera, otherwise the default', () => {
    expect(sourceOf(effective, ['schedule'])).toEqual({ kind: 'own', keys: ['schedule'] });
    expect(sourceOf(effective, ['enabled'])).toEqual({ kind: 'default' });
    expect(sourceOf(effective, ['motion_records'])).toEqual({ kind: 'default' });
    expect(sourceOf(effective, ['source'])).toEqual({ kind: 'default' });
  });

  it('resolving the two items as the server does gives the fixture view, values, sources and versions', () => {
    const analysis = { version: effective.analysis_version, value: analysisFixture.value as AnalysisSettings };
    const own = { version: effective.camera_analysis_version, value: { schedule: 'gate', preview_every_us: 30_000_000 } };
    expect(resolveEffective(CAMERA, analysis, own)).toEqual(effective);
    // The fixture's own item holds only the schedule: then the stills cadence is the default's.
    const fixtureOwn = { version: cameraAnalysisFixture.version, value: cameraAnalysisFixture.value };
    const resolved = resolveEffective(CAMERA, analysis, fixtureOwn);
    expect(resolved.sources.schedule).toBe('camera');
    expect(resolved.sources.preview_every_us).toBe('server');
    expect(resolved.values.preview_every_us).toBe(10_000_000);
  });

  it('a camera’s own values in words, the two stills keys as one', () => {
    expect(ownWords({ schedule: 'gate', preview_every_us: 30_000_000 }, analysisFixture.value.defaults as AnalysisSettings['defaults']))
      .toEqual(['How often to look: when something moves', 'Stills: every 30 seconds']);
    expect(ownWords({ preview: false, preview_every_us: 60_000_000, source: 'main' }, analysisFixture.value.defaults as AnalysisSettings['defaults']))
      .toEqual(['Stills: off', 'Stream analysed: the main stream']);
  });

  it('the list and plain motion are one entry, said as the row says them', () => {
    const defaults = { ...analysisFixture.value.defaults, record_classes: null, motion_records: false } as AnalysisSettings['defaults'];
    const own = (value: Record<string, unknown>) => ownWords(value as never, defaults);
    // A list, with plain motion and without.
    expect(own({ record_classes: [302], motion_records: true })).toEqual(['Starts a recording: cats and plain motion']);
    expect(own({ record_classes: [302] })).toEqual(['Starts a recording: only cats']);
    // Only plain motion its own: the entry still says the whole row, with the list it inherits.
    expect(own({ schedule: 'gate', motion_records: true })).toEqual(['How often to look: when something moves', 'Starts a recording: anything recognised and plain motion']);
    // Anything and nothing recognised.
    expect(own({ record_classes: null })).toEqual(['Starts a recording: anything recognised']);
    expect(own({ record_classes: [] })).toEqual(['Starts a recording: nothing recognised']);
    expect(own({ record_classes: [], motion_records: true })).toEqual(['Starts a recording: only plain motion']);
  });
});

describe('the Stills row (5.4)', () => {
  it('mixed sources: Own value, and the help line says which part is whose', () => {
    // The fixture: `preview` from the defaults, the cadence the camera's own.
    expect(sourceOf(effective, ['preview', 'preview_every_us'])).toEqual({ kind: 'own', keys: ['preview_every_us'] });
    expect(stillsSourceLine(effective)).toBe('On from Defaults; every 30 s for this camera.');
    const turnedOn = { ...effective, sources: { ...effective.sources, preview: 'camera', preview_every_us: 'server' }, values: { ...effective.values, preview_every_us: 10_000_000 } };
    expect(stillsSourceLine(turnedOn)).toBe('Turned on for this camera; every 10 s from Defaults.');
    const turnedOff = { ...turnedOn, values: { ...turnedOn.values, preview: false } };
    expect(stillsSourceLine(turnedOff)).toBe('Turned off for this camera; every 10 s from Defaults when on.');
    // Both from one place: no extra line.
    expect(stillsSourceLine({ ...effective, sources: { ...effective.sources, preview_every_us: 'server' } })).toBeNull();
  });

  it('Off is preview false; the pop-up shows the cadence while on', () => {
    expect(stillsChoice({ preview: false, preview_every_us: 30_000_000 })).toBe('off');
    expect(stillsChoice({ preview: true, preview_every_us: 30_000_000 })).toBe(30_000_000);
    expect(stillsPerDay(10_000_000)).toBe('About 60 MB a day');
    expect(stillsPerDay(60_000_000)).toBe('About 10 MB a day');
  });

  it('leaving Off writes preview true and the chosen cadence in one PUT, with the opt-in', async () => {
    const server = new Server();
    server.own = { version: 3, value: { preview: false } };
    const writer = ownWriter(server);
    const outcome = await writer.save(writer.begin(), ownChange(stillsPatch(60_000_000)));
    expect(outcome.kind).toBe('saved');
    expect(server.ownPuts).toEqual([{ body: { preview: true, preview_every_us: 60_000_000 }, preview: true, match: '"3"' }]);
    expect(server.own.value).toEqual({ preview: true, preview_every_us: 60_000_000 });
  });

  it('choosing Off writes only preview false: the camera’s cadence is kept for later', async () => {
    const server = new Server();
    const writer = ownWriter(server);
    await writer.save(writer.begin(), ownChange(stillsPatch('off')));
    expect(server.ownPuts.map((put) => put.body)).toEqual([{ schedule: 'gate', preview_every_us: 30_000_000, preview: false }]);
  });

  it('Use default on the Stills row removes both keys the camera holds, in one PUT', async () => {
    const server = new Server();
    server.own = { version: 2, value: { schedule: 'gate', preview: true, preview_every_us: 30_000_000 } };
    const writer = ownWriter(server);
    await writer.save(writer.begin(), useDefaultChange(['preview', 'preview_every_us']));
    expect(server.ownPuts.map((put) => put.body)).toEqual([{ schedule: 'gate' }]);
    // With the opt-in, leaving the cadence out clears it on the server.
    expect(server.own.value).toEqual({ schedule: 'gate' });
  });

  it('every timed choice writes the switch with its cadence, so a camera’s choice stands on its own', () => {
    expect(stillsPatch(30_000_000)).toEqual({ preview: true, preview_every_us: 30_000_000 });
    expect(stillsPatch(60_000_000)).toEqual({ preview: true, preview_every_us: 60_000_000 });
    expect(stillsPatch('off')).toEqual({ preview: false });
    // Use default on a camera's Stills row is always both keys.
    expect(STILLS_KEYS).toEqual(['preview', 'preview_every_us']);
  });

  it('Use default on Stills with only the cadence seen its own, and the switch set elsewhere, is reviewed', async () => {
    const server = new Server();
    server.own = { version: 2, value: { preview_every_us: 30_000_000 } };
    const writer = ownWriter(server);
    const baseline = writer.begin();
    server.own = { version: 3, value: { preview_every_us: 30_000_000, preview: false } };
    const outcome = await writer.save(baseline, useDefaultChange(STILLS_KEYS));
    expect(outcome.kind).toBe('review');
    expect(server.own.value).toEqual({ preview_every_us: 30_000_000, preview: false });
  });
});

describe('the PUT for /analysis', () => {
  it('never carries the installed models; it carries the stills space and the defaults’ cadence', () => {
    const value = analysisFixture.value as AnalysisSettings;
    const opted = analysisPut(value, false);
    expect('models' in opted).toBe(false);
    expect(opted.preview_max_bytes).toBe(20_000_000_000);
    expect(opted.defaults.preview_every_us).toBe(10_000_000);
    expect(opted.detector).toEqual({ model: 'rf-detr-nano@1', compute: 'ane' });
  });
});

describe('fields this version of the app doesn’t know', () => {
  it('the PUT for /analysis carries every member it got and didn’t change, in the defaults too', async () => {
    const value = { ...analysisFixture.value, future_member: { level: 2 }, defaults: { ...analysisFixture.value.defaults, future_key: 3 } } as unknown as AnalysisSettings;
    const body = analysisPut(value, false) as Record<string, unknown> & PutAnalysisSettings;
    expect(body.future_member).toEqual({ level: 2 });
    expect((body.defaults as Record<string, unknown>).future_key).toBe(3);
    expect('models' in body).toBe(false);
    // Through the writer: a schedule change keeps the member on the server.
    const server = new Server();
    server.analysis_ = { version: 1, value };
    const writer = analysisWriter(server);
    expect((await writer.save(writer.begin(), defaultsChange({ schedule: 'gate' }))).kind).toBe('saved');
    expect((server.analysis_.value as unknown as Record<string, unknown>).future_member).toEqual({ level: 2 });
    expect((server.analysis_.value.defaults as Record<string, unknown>).future_key).toBe(3);
  });

  it('Use Defaults clears every own value, and names the ones it doesn’t know by their keys', async () => {
    const own = { schedule: 'gate', foo: 1 } as CameraAnalysis;
    expect(unknownOverrides(own)).toEqual(['foo']);
    expect(unknownWords(['foo'])).toBe('1 setting this version of the app doesn’t know: foo');
    expect(unknownWords(['foo', 'bar'])).toBe('2 settings this version of the app doesn’t know: foo, bar');
    expect(unknownWords([])).toBeNull();
    const server = new Server();
    server.own = { version: 2, value: own };
    const writer = ownWriter(server);
    expect((await writer.save(writer.begin(), useDefaultsChange(own))).kind).toBe('saved');
    expect(server.ownPuts.map((put) => put.body)).toEqual([{}]);
  });
});

describe('interleaved edits from Detection and Storage to /analysis', () => {
  it('both pages’ writes begun on one version: the second is sent again on the first’s item, and neither is lost', async () => {
    const server = new Server();
    // Detection and Storage each have a writer of their own on the shared adapter (Storage's side through the adapter
    // directly, without the Storage page), both made against version 1 and neither
    // hearing of the other through a mirror.
    const detection = analysisWriter(server);
    const storage = analysisWriter(server);
    const detectionBaseline = detection.begin();
    const storageBaseline = storage.begin();
    const held = gate();
    server.hold = held.opened;
    const first = detection.save(detectionBaseline, defaultsChange({ schedule: 'steady-2' }));
    // Storage's write goes while Detection's is still out at the server.
    const second = storage.save(storageBaseline, stillsSpaceChange(50_000_000_000));
    await Promise.resolve();
    held.open();
    expect((await first).kind).toBe('saved');
    expect((await second).kind).toBe('saved');
    expect(server.analysis_.value.defaults.schedule).toBe('steady-2');
    expect(server.analysis_.value.preview_max_bytes).toBe(50_000_000_000);
    // Storage's first PUT was against version 1 and refused; its second carried Detection's schedule as the server had it.
    expect(server.analysisPuts.map((put) => put.match)).toEqual(['"1"', '"1"', '"2"']);
    expect(server.analysisPuts[2].body.defaults.schedule).toBe('steady-2');
    expect(server.analysisPuts.every((put) => put.preview)).toBe(true);
  });

  it('and the other way round: a schedule saved after the stills space keeps the new space', async () => {
    const server = new Server();
    const detection = analysisWriter(server);
    const storage = analysisWriter(server);
    const baseline = detection.begin();
    expect((await storage.save(storage.begin(), stillsSpaceChange(5_000_000_000))).kind).toBe('saved');
    expect((await detection.save(baseline, defaultsChange({ schedule: 'gate' }))).kind).toBe('saved');
    expect(server.analysis_.value.preview_max_bytes).toBe(5_000_000_000);
    expect(server.analysis_.value.defaults.schedule).toBe('gate');
  });
});

describe('a 412 through the engine', () => {
  it('the same field changed elsewhere: nothing sent again, and the line says what the server has', async () => {
    const server = new Server();
    const writer = analysisWriter(server);
    const baseline = writer.begin();
    server.analysis_ = { version: 2, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, schedule: 'always-10' } } };
    const editorLines: string[] = [];
    const editor = new AnalysisEditor(writer, () => true, (lines) => { const line = lines.get('schedule'); if (line) editorLines.push(line.text); });
    const outcome = await editor.save('schedule', defaultsChange({ schedule: 'gate' }), (value) => value.defaults.schedule, baseline);
    expect(outcome?.kind).toBe('conflict');
    expect(server.analysisPuts).toHaveLength(1);
    expect(server.analysis_.value.defaults.schedule).toBe('always-10');
    expect(editor.lines.get('schedule')?.text).toBe('Changed on another device a moment ago, to always-10, so your change to gate wasn’t made.');
    expect(editor.lines.get('schedule')?.action?.kind).toBe('change-to');
  });

  it('a two-field change against an item changed elsewhere is reviewed: its line offers the review, never Change to', async () => {
    const server = new Server();
    server.own = { version: 3, value: { preview: false } };
    const writer = ownWriter(server);
    const baseline = writer.begin();
    server.own = { version: 4, value: { preview: false, enabled: false } };
    writer.observe({ version: 4, value: server.own.value });
    const outcome = await writer.save(baseline, ownChange(stillsPatch(10_000_000)));
    expect(outcome.kind).toBe('review');
    expect(server.ownPuts).toHaveLength(0);
    const line = analysisLine(outcome, (own) => (own.preview ? 'on' : 'off'), server.own.value);
    expect(line).toEqual({ tone: 'slow', text: 'Changed on another device while you were editing.', action: { label: 'Review Changes', kind: 'review' } });
  });

  it('the review keeps the values now and yours until the person takes it, which sends yours on top of them', async () => {
    const server = new Server();
    server.own = { version: 3, value: { preview: false } };
    const writer = ownWriter(server);
    const baseline = writer.begin();
    server.own = { version: 4, value: { preview: false, schedule: 'gate' } };
    writer.observe({ version: 4, value: server.own.value });
    const reviews: string[] = [];
    const editor = new AnalysisEditor(writer, () => true, () => {}, (review) => reviews.push(review.row));
    const say = (own: CameraAnalysis) => (own.preview ? `every ${Number(own.preview_every_us ?? 0) / 1e6} seconds` : 'off');
    expect((await editor.save('stills', ownChange(stillsPatch(60_000_000)), say, baseline))?.kind).toBe('review');
    const pending = editor.review('stills')!;
    expect(say(pending.current.value)).toBe('off');
    expect(say(pending.wanted)).toBe('every 60 seconds');
    // The line's button opens the review; nothing is sent until it is taken.
    editor.action('stills');
    expect(reviews).toEqual(['stills']);
    expect(server.ownPuts).toHaveLength(0);
    expect((await editor.take('stills'))?.kind).toBe('saved');
    expect(server.own.value).toEqual({ preview: true, preview_every_us: 60_000_000, schedule: 'gate' });
    expect(server.ownPuts.map((put) => put.match)).toEqual(['"4"']);
    expect(editor.review('stills')).toBeUndefined();
    expect(editor.lines.get('stills')).toBeUndefined();
  });

  it('Use Defaults removes only the own values the person saw: one set meanwhile is reviewed, not removed unseen', async () => {
    const server = new Server();
    const writer = ownWriter(server);
    const seen = { version: server.own.version, value: server.own.value };
    server.own = { version: 3, value: { ...server.own.value, source: 'main' } };
    const outcome = await writer.save({ version: seen.version, value: seen.value }, useDefaultsChange(seen.value));
    expect(outcome.kind).toBe('review');
    expect(server.own.value).toEqual({ schedule: 'gate', preview_every_us: 30_000_000, source: 'main' });
    // Without a change elsewhere it removes every own value.
    const fresh = new Server();
    const clean = ownWriter(fresh);
    expect((await clean.save(clean.begin(), useDefaultsChange(fresh.own.value))).kind).toBe('saved');
    expect(fresh.ownPuts.map((put) => put.body)).toEqual([{}]);
  });

  it('Use Defaults of one own value is still reviewed when the camera gained another meanwhile', async () => {
    const server = new Server();
    server.own = { version: 2, value: { schedule: 'gate' } };
    const writer = ownWriter(server);
    const baseline = writer.begin();
    server.own = { version: 3, value: { schedule: 'gate', source: 'main' } };
    const outcome = await writer.save(baseline, useDefaultsChange(baseline.value));
    expect(outcome.kind).toBe('review');
    if (outcome.kind === 'review') expect(outcome.current.value).toEqual({ schedule: 'gate', source: 'main' });
    expect(server.own.value).toEqual({ schedule: 'gate', source: 'main' });
  });

  it('Use Defaults reads the defaults it adopts on every confirmation, and keeps the version of that read', async () => {
    const server = new Server();
    let reads = 0;
    const counted = { analysis: async () => { reads++; return server.analysis(); } };
    const own: CameraAnalysis = { schedule: 'gate', preview: false };
    const shown = server.analysis_.value.defaults;
    expect(adoptedDefaults(own, shown)).toEqual({ schedule: shown.schedule, preview: shown.preview, preview_every_us: shown.preview_every_us });
    // Nothing moved: still read, and the same.
    expect(await readAdopted(counted, own, shown)).toMatchObject({ kind: 'same', version: server.analysis_.version });
    expect(reads).toBe(1);
    // A default it doesn't take moves: the same.
    server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, source: 'main' } } };
    expect((await readAdopted(counted, own, shown)).kind).toBe('same');
    // One it takes moves: moved, with what was read and the version it was read at.
    server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, schedule: 'steady-2' } } };
    expect(await readAdopted(counted, own, shown)).toMatchObject({ kind: 'moved', version: server.analysis_.version, defaults: { schedule: 'steady-2' } });
    expect(reads).toBe(3);
    // A read that fails: failed.
    expect((await readAdopted({ analysis: async () => ({ ok: false, kind: 'network', message: 'down' }) }, own, shown)).kind).toBe('failed');
  });

  it('a Stills row’s Use default reads the defaults it adopts before sending: moved ones are reviewed, nothing sent', async () => {
    const server = new Server();
    server.own = { version: 2, value: { preview: true, preview_every_us: 60_000_000 } };
    const writer = ownWriter(server);
    let lines: ReadonlyMap<string, unknown> = new Map();
    const editor = new AnalysisEditor(writer, () => true, (next) => { lines = next; });
    const keys = ['preview', 'preview_every_us'];
    const pick = (defaults: AnalysisSettings['defaults']) => rowFigures(defaults, {}, keys);
    const words = (figures: unknown) => (own: CameraAnalysis, full?: boolean) =>
      valueWords('stills', { ...server.analysis_.value.defaults, ...(figures as object), ...own } as AnalysisSettings['defaults'], full);
    const adopt = {
      shown: pick(server.analysis_.value.defaults),
      read: async () => {
        const read = await server.analysis();
        return read.ok ? { ...read, value: pick(read.value.value.defaults) } : read;
      },
      say: words,
    };
    // The default cadence moves from 10 s to 30 s after the row was shown.
    server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, preview_every_us: 30_000_000 } } };
    const outcome = await editor.save('stills', useDefaultChange(keys), words(adopt.shown), undefined, adopt);
    expect(outcome?.kind).toBe('review');
    expect(server.ownPuts).toHaveLength(0);
    expect(lines.get('stills')).toEqual({ tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } });
    // The review says what the reset gives now: every 30 seconds.
    expect(reviewWords(editor.review('stills')!)).toEqual(['every 60 seconds', 'every 30 seconds']);
    // Unmoved, it is sent after one read.
    const fresh = new Server();
    fresh.own = { version: 2, value: { preview: true, preview_every_us: 60_000_000 } };
    const clean = new AnalysisEditor(ownWriter(fresh), () => true, () => {});
    const same = { ...adopt, shown: pick(fresh.analysis_.value.defaults), read: async () => ({ ...(await fresh.analysis()), value: pick(fresh.analysis_.value.defaults) }) as never };
    expect((await clean.save('stills', useDefaultChange(keys), words(same.shown), undefined, same))?.kind).toBe('saved');
    expect(fresh.own.value).toEqual({});
  });

  it('the sheet lists each own value with the default it takes', () => {
    const defaults = { ...(analysisFixture.value.defaults as AnalysisSettings['defaults']), schedule: 'steady-1', source: 'sub' } as AnalysisSettings['defaults'];
    expect(resetWords({ schedule: 'gate', source: 'main' }, defaults)).toEqual([
      'How often to look: When something moves → About once a second',
      'Stream analysed: The main stream → The sub stream',
    ]);
  });

  it('a camera edit starts from what was shown: an inherited value moved meanwhile is a conflict, never a silent save', async () => {
    const server = new Server();
    server.own = { version: 2, value: {} };
    server.analysis_.value.defaults.duplicate_iou = 0.7;
    let defaultsVersion = server.analysis_.version;
    const writer = new ItemWriter(cameraAnalysisAdapter(server, CAMERA, () => null, () => ({ analysis: defaultsVersion })), context,
      { version: 2, value: {} });
    let lines: ReadonlyMap<string, unknown> = new Map();
    const editor = new AnalysisEditor(writer, () => true, (next) => { lines = next; });
    const percent = (value: unknown) => `${Math.round(Number(value) * 100)}%`;
    const figures = (defaults: AnalysisSettings['defaults']) => rowFigures(defaults, {}, ['duplicate_iou']);
    // The field is focused while the camera follows the default of 70%.
    editor.start('duplicate-iou', {
      baseline: writer.begin(),
      figures: {
        shown: figures(server.analysis_.value.defaults),
        deps: { analysis: defaultsVersion },
        read: async () => {
          const read = await server.analysis();
          return read.ok ? { ...read, value: figures(read.value.value.defaults) } : read;
        },
        say: (impact) => (own: CameraAnalysis) => percent(own.duplicate_iou ?? (impact as { duplicate_iou: number }).duplicate_iou),
      },
    });
    // Another admin moves the default to 80% while 75 is typed.
    server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, duplicate_iou: 0.8 } } };
    defaultsVersion = server.analysis_.version;
    const say = (own: CameraAnalysis) => percent(own.duplicate_iou ?? server.analysis_.value.defaults.duplicate_iou);
    expect((await editor.save('duplicate-iou', ownChange({ duplicate_iou: 0.75 }), say))?.kind).toBe('reconfirm');
    expect(server.ownPuts).toHaveLength(0);
    expect(lines.get('duplicate-iou')).toEqual({
      tone: 'slow', text: 'Changed on another device a moment ago, to 80%, so your change to 75% wasn’t made.',
      action: { label: 'Change to 75%', kind: 'change-to' },
    });
    // Change to 75% makes it on what the server has now.
    await editor.action('duplicate-iou');
    expect(server.own.value).toEqual({ duplicate_iou: 0.75 });
    // Without an edit begun, a save starts from what is shown when it is made.
    expect((await editor.save('duplicate-iou', ownChange({ duplicate_iou: 0.85 }), say))?.kind).toBe('saved');
  });

  it('a confidence_order refusal says the reason in words', async () => {
    const server = new Server();
    server.putAnalysis = async (): Promise<Result<never>> => ({ ok: false, kind: 'api', code: 'unknown', status: 422,
      error: { code: 'invalid_value', message: 'Camera: the confidence to start a box (0.2) is below the minimum confidence (0.5).', reason: 'confidence_order' } });
    const say = (value: AnalysisSettings) => `${Math.round(value.defaults.min_confidence! * 100)}%`;
    let lines: ReadonlyMap<string, unknown> = new Map();
    const editor = new AnalysisEditor(analysisWriter(server), () => true, (next) => { lines = next; });
    expect((await editor.save('min-confidence', defaultsChange({ min_confidence: 0.5 }), say))?.kind).toBe('refused');
    expect(lines.get('min-confidence')).toEqual({ tone: 'bad', text: REASONS.confidence_order });
  });

  it('a default edit starts when its field is focused: a change elsewhere while typing is a conflict', async () => {
    const server = new Server();
    const writer = analysisWriter(server);
    let lines: ReadonlyMap<string, unknown> = new Map();
    const editor = new AnalysisEditor(writer, () => true, (next) => { lines = next; });
    editor.start('duplicate-iou', { baseline: writer.begin() });
    server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, duplicate_iou: 0.8 } } };
    // The mirror brings it before the field is left.
    writer.observe({ version: server.analysis_.version, value: server.analysis_.value });
    const say = (value: AnalysisSettings) => `${Math.round(value.defaults.duplicate_iou * 100)}%`;
    expect((await editor.save('duplicate-iou', defaultsChange({ duplicate_iou: 0.75 }), say))?.kind).toBe('conflict');
    expect(server.analysisPuts).toHaveLength(0);
    expect((lines.get('duplicate-iou') as { text: string }).text).toBe('Changed on another device a moment ago, to 80%, so your change to 75% wasn’t made.');
  });

  it('a two-field change whose inherited value moved is reviewed, and Use Yours reads the defaults again', async () => {
    const server = new Server();
    server.own = { version: 2, value: {} };
    server.analysis_.value.defaults = { ...server.analysis_.value.defaults, preview: true, preview_every_us: 10_000_000 };
    let defaultsVersion = server.analysis_.version;
    const writer = new ItemWriter(cameraAnalysisAdapter(server, CAMERA, () => null, () => ({ analysis: defaultsVersion })), context,
      { version: 2, value: {} });
    let lines: ReadonlyMap<string, unknown> = new Map();
    const editor = new AnalysisEditor(writer, () => true, (next) => { lines = next; });
    const keys = ['preview', 'preview_every_us'];
    const pick = (defaults: AnalysisSettings['defaults']) => rowFigures(defaults, {}, keys);
    const words = (figures: unknown) => (own: CameraAnalysis, full?: boolean) =>
      valueWords('stills', { ...server.analysis_.value.defaults, ...(figures as object), ...own } as AnalysisSettings['defaults'], full);
    const figures = {
      shown: pick(server.analysis_.value.defaults),
      deps: { analysis: defaultsVersion },
      read: async () => {
        const read = await server.analysis();
        return read.ok ? { ...read, value: pick(read.value.value.defaults) } : read;
      },
      say: words,
    };
    const cadence = (every: number) => {
      server.analysis_ = { version: server.analysis_.version + 1, value: { ...server.analysis_.value, defaults: { ...server.analysis_.value.defaults, preview_every_us: every } } };
      defaultsVersion = server.analysis_.version;
    };
    editor.start('stills', { baseline: writer.begin(), figures });
    cadence(30_000_000);
    const outcome = await editor.save('stills', ownChange(stillsPatch(60_000_000)), words({}));
    expect(outcome?.kind).toBe('review');
    expect(lines.get('stills')).toEqual({ tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } });
    expect(reviewWords(editor.review('stills')!)).toEqual(['every 30 seconds', 'every 60 seconds']);
    expect(server.ownPuts).toHaveLength(0);
    // It moves once more while the review is open: Use Yours asks again, nothing sent.
    cadence(5_000_000);
    expect((await editor.take('stills'))?.kind).toBe('review');
    expect(server.ownPuts).toHaveLength(0);
    expect(reviewWords(editor.review('stills')!)).toEqual(['every 5 seconds', 'every 60 seconds']);
    // Unmoved since: sent.
    expect((await editor.take('stills'))?.kind).toBe('saved');
    expect(server.own.value).toEqual({ preview: true, preview_every_us: 60_000_000 });
  });

  it('the model, once confirmed, is one field: a compute change elsewhere is sent again under it', async () => {
    const server = new Server();
    server.analysis_.value.models = [...(server.analysis_.value.models ?? []), { ...server.analysis_.value.models![0], name: 'rf-detr-small', input: 512 }];
    const writer = analysisWriter(server);
    const baseline = writer.begin();
    server.analysis_ = { version: 2, value: { ...server.analysis_.value, detector: { ...server.analysis_.value.detector, compute: 'gpu' } } };
    expect((await writer.save(baseline, modelChange('rf-detr-small@1'))).kind).toBe('saved');
    expect(server.analysis_.value.detector).toEqual({ model: 'rf-detr-small@1', compute: 'gpu' });
  });
});

describe('the reset says everything it clears', () => {
  const defaults = { ...(analysisFixture.value.defaults as AnalysisSettings['defaults']), preview: false, preview_every_us: 10_000_000 };

  it('Stills Off on both sides with another cadence names both cadences', () => {
    expect(resetWords({ preview: false, preview_every_us: 30_000_000 }, defaults))
      .toEqual(['Stills: Off, every 30 seconds when on → Off, every 10 seconds when on']);
    // A difference the plain words show needs no more.
    expect(resetWords({ preview: true, preview_every_us: 30_000_000 }, defaults)).toEqual(['Stills: Every 30 seconds → Off']);
  });

  it('a Stills review whose plain words are the same names the cadences', () => {
    const say = (own: CameraAnalysis, full?: boolean) => valueWords('stills', { ...defaults, ...own }, full);
    const review = { row: 'stills', current: { version: 3, value: { preview_every_us: 30_000_000 } }, wanted: {}, change: useDefaultChange(['preview_every_us']), say };
    expect(reviewWords(review)).toEqual(['off, every 30 seconds when on', 'off, every 10 seconds when on']);
    expect(reviewWords({ ...review, current: { version: 3, value: { preview: true } } })).toEqual(['every 10 seconds', 'off']);
  });

  it('known keys are checked as own properties: an override named constructor or toString is listed by its key', () => {
    const own = JSON.parse('{"constructor": 1, "toString": 2, "schedule": "gate"}') as CameraAnalysis;
    expect(unknownOverrides(own)).toEqual(['constructor', 'toString']);
    expect(ownWords(own, defaults)).toEqual(['How often to look: when something moves', '2 settings this version of the app doesn’t know: constructor, toString']);
  });
});

describe('inputs take the documented ranges', () => {
  it('the proportions take every W:H with each side a whole number from 1 to 64', () => {
    for (const ok of ['16:9', '64:27', '1:1', '64:64', '1:64']) expect(aspectValid(ok)).toBe(true);
    for (const bad of ['65:1', '0:9', '01:2', '16/9', '16:9:1', '1.5:1', ' 16:9', '']) expect(aspectValid(bad)).toBe(false);
  });

  it('thresholds keep the precision shown: 72.5% shows and saves as 0.725', () => {
    expect(percentText(0.725)).toBe('72.5');
    expect(percentText(0.7)).toBe('70');
    expect(percentValue('72.5')).toBe(0.725);
    expect(percentValue('62.5')).toBe(0.625);
    expect(percentValue('100')).toBe(1);
    for (const bad of ['49.9', '100.5', 'abc', '']) expect(percentValue(bad)).toBeNull();
    // Up to two decimals save exactly; more are refused, never rounded.
    expect(percentValue('72.55')).toBe(0.7255);
    expect(percentValue('72.555')).toBeNull();
    expect(percentValue('1e2')).toBeNull();
    const defaults = analysisFixture.value.defaults as AnalysisSettings['defaults'];
    expect(valueWords('duplicate_contained', { ...defaults, duplicate_contained: 0.725 })).toBe('72.5%');
  });

  it('the confidence thresholds take their own ranges, read as the defaults when the server leaves them out, and are named', () => {
    // Minimum confidence 10 to 90, confidence to start a box 15 to 95, each with up to two decimals.
    const [minLow, minHigh] = THRESHOLD_RANGE.min_confidence;
    const [strongLow, strongHigh] = THRESHOLD_RANGE.strong_confidence;
    expect([minLow, minHigh, strongLow, strongHigh]).toEqual([10, 90, 15, 95]);
    expect(percentValue('10', minLow, minHigh)).toBe(0.1);
    expect(percentValue('30', minLow, minHigh)).toBe(0.3);
    expect(percentValue('90', minLow, minHigh)).toBe(0.9);
    for (const bad of ['9.99', '90.01', '30.555', '']) expect(percentValue(bad, minLow, minHigh)).toBeNull();
    expect(percentValue('15', strongLow, strongHigh)).toBe(0.15);
    expect(percentValue('95', strongLow, strongHigh)).toBe(0.95);
    for (const bad of ['14.99', '95.01']) expect(percentValue(bad, strongLow, strongHigh)).toBeNull();
    expect(percentRange(10, 90)).toBe('Use a percentage from 10 to 90, with up to two decimals.');

    const defaults = analysisFixture.value.defaults as AnalysisSettings['defaults'];
    expect(valueWords('min_confidence', { ...defaults, min_confidence: 0.3 })).toBe('30%');
    expect(valueWords('strong_confidence', { ...defaults, strong_confidence: 0.55 })).toBe('55%');
    // A server that predates them leaves them out: the figures are the ones it uses.
    const { min_confidence: _min, strong_confidence: _strong, ...old } = defaults;
    expect(valueWords('min_confidence', old as AnalysisSettings['defaults'])).toBe('15%');
    expect(valueWords('strong_confidence', old as AnalysisSettings['defaults'])).toBe('35%');
    expect(ROW_TITLES.min_confidence).toBe('Minimum confidence');
    expect(ROW_TITLES.strong_confidence).toBe('Confidence to start a box');
  });

  it('the close-up looks run from off to 4, read as off when the server leaves them out, and are said in words', () => {
    const defaults = analysisFixture.value.defaults as AnalysisSettings['defaults'];
    expect(DETAIL_TILES).toEqual([0, 1, 2, 3, 4]);
    expect(DETAIL_TILES.map(detailTilesLabel)).toEqual(['Off', '1 close-up', '2 close-ups', '3 close-ups', '4 close-ups']);
    expect(detailTiles(defaults)).toBe(0);
    const { detail_tiles: _tiles, ...old } = defaults;
    expect(detailTiles(old as AnalysisSettings['defaults'])).toBe(0);
    expect(valueWords('detail_tiles', defaults)).toBe('off');
    expect(valueWords('detail_tiles', { ...defaults, detail_tiles: 2 })).toBe('2 close-ups');
    expect(rowKeys('detail-tiles')).toEqual(['detail_tiles']);
    expect(ownWords({ detail_tiles: 2 }, defaults)).toEqual(['Look closer for small things: 2 close-ups']);
  });
});

describe('the detector', () => {
  const models = analysisFixture.value.models;

  it('names a package as people read it, with its version and licence', () => {
    expect(modelName(models[0])).toBe('RF-DETR Nano');
    expect(modelLine(models[0])).toBe('RF-DETR Nano · version 1 · Apache-2.0 licence');
    expect(modelName({ name: 'fake-detector', family: 'test' })).toBe('fake-detector');
  });

  it('unset means the first installed package; a named one that isn’t installed is said', () => {
    expect(chosenModel({ detector: { compute: 'ane', model: null }, models }).model?.name).toBe('rf-detr-nano');
    expect(chosenModel({ detector: { compute: 'ane', model: 'rf-detr-nano@1' }, models }).missing).toBeNull();
    expect(chosenModel({ detector: { compute: 'ane', model: 'gone@2' }, models })).toEqual({ model: null, missing: 'gone@2' });
    expect(chosenModel({ detector: { compute: 'ane' }, models: [] })).toEqual({ model: null, missing: null });
  });

  it('unset shows the model that runs, not the first in the list', () => {
    const pkg = (name: string) => ({ ...models[0], name, model: name, version: '2' });
    const unset = { detector: { compute: 'ane' as const, model: null }, models: [pkg('rf-detr-medium'), pkg('rf-detr-small')] };
    const health = new Map([['a', {}], ['b', { analysis: { model: 'rf-detr-small@2' } }]]) as unknown as ReadonlyMap<string, Health>;
    expect(runningModel(health)).toBe('rf-detr-small@2');
    expect(chosenModel(unset, runningModel(health)).model?.name).toBe('rf-detr-small');
    // Nothing said yet, and a choice made: as before.
    expect(chosenModel(unset, runningModel(new Map())).model?.name).toBe('rf-detr-medium');
    expect(chosenModel({ ...unset, detector: { compute: 'ane', model: 'rf-detr-medium@2' } }, 'rf-detr-small@2').model?.name).toBe('rf-detr-medium');
  });

  it('unset is the first installed package in name and version order, as the server chooses, whatever the list order', () => {
    const pkg = (name: string, version: string) => ({ ...models[0], name, version });
    const unsorted = [pkg('fake', '2'), pkg('fake', '10'), pkg('fake', '1'), pkg('aaa', '9')];
    expect(chosenModel({ detector: { compute: 'ane', model: null }, models: unsorted }).model).toMatchObject({ name: 'aaa', version: '9' });
    // Versions compare as the server's strings do: "10" before "2".
    const fakes = unsorted.filter((each) => each.name === 'fake');
    expect(chosenModel({ detector: { compute: 'ane', model: null }, models: fakes }).model).toMatchObject({ name: 'fake', version: '1' });
    expect(chosenModel({ detector: { compute: 'ane', model: null }, models: [pkg('fake', '2'), pkg('fake', '10')] }).model).toMatchObject({ version: '10' });
  });

  it('the menu has one line per model, and its Neural Engine package none of its own', () => {
    const pkg = (name: string, version: string, model: string | null = name) => ({ ...models[0], name, version, model });
    const installed = [pkg('rf-detr-medium', '9'), pkg('rf-detr-medium', '10'), pkg('rf-detr-medium-ane', '10', 'rf-detr-medium'), pkg('rf-detr-small', '1')];
    const lines = (model: string | null, list = installed) => modelChoices({ detector: { compute: 'ane', model }, models: list }).map((each) => `${each.name}@${each.version}`);
    // The newest of a model not in use; the package in use for the one that is, whichever it is.
    expect(lines('rf-detr-small@1')).toEqual(['rf-detr-medium@10', 'rf-detr-small@1']);
    // With a newer version of the one in use installed, still one: the server moves to that by itself.
    expect(lines('rf-detr-medium@9')).toEqual(['rf-detr-medium@9', 'rf-detr-small@1']);
    expect(lines('rf-detr-medium@10')).toEqual(['rf-detr-medium@10', 'rf-detr-small@1']);
    expect(lines('rf-detr-medium-ane@10')).toEqual(['rf-detr-medium-ane@10', 'rf-detr-small@1']);
    expect(modelLine(installed[2])).toBe('RF-DETR Medium · version 10 · Apache-2.0 licence');
    // Only the Neural Engine package installed: it stands for its model.
    expect(lines(null, [installed[2]])).toEqual(['rf-detr-medium-ane@10']);
    // An older server doesn't name the model: a line for each package.
    expect(lines(null, [pkg('fake', '1', null), pkg('fake', '2', null)])).toEqual(['fake@1', 'fake@2']);
  });

  it('Runs on offers the Neural Engine and the GPU; the earlier Any means the Neural Engine', () => {
    expect(COMPUTES.map((each) => each.label)).toEqual(['Neural Engine', 'GPU']);
    const runsOn = (compute: string) => computeOf({ detector: { compute: compute as 'ane', model: null } });
    expect([runsOn('ane'), runsOn('gpu'), runsOn('all')]).toEqual(['ane', 'gpu', 'ane']);
  });

  it('Runs on: a Linux server says what it is, with its reason, in place of the choice; a Mac’s server has the choice as before', () => {
    type Place = NonNullable<NonNullable<Health['analysis']>['detector']>;
    const on = (detector?: Place) => new Map([
      ['off', { ...health('running'), analysis: null }],
      ['front', health('running', detector ? { detector } : {})],
    ]);
    const linux = ['analysis.v1', 'analysis.detector_place'];
    const help = 'The graphics card if the server can use it, otherwise the processor.';
    expect(runsOn(linux, on({ on: 'card', name: 'AMD Radeon RX 6500 XT', reason: null })))
      .toEqual({ help, choice: false, name: 'AMD Radeon RX 6500 XT', line: null });
    const slow = 'The processor does the detecting, which is slow: there is no graphics card with a Vulkan driver, or the server may not use it.';
    expect(runsOn(linux, on({ on: 'processor', name: 'AMD Ryzen 9 5900XT 16-Core Processor', reason: slow })))
      .toEqual({ help, choice: false, name: 'AMD Ryzen 9 5900XT 16-Core Processor', line: { tone: 'info', text: slow } });
    const nothing = 'Nothing is being detected: the chosen model rf-detr-large@2026.12.2 is not installed.';
    expect(runsOn(linux, on({ on: 'none', name: null, reason: nothing })))
      .toEqual({ help, choice: false, name: null, line: { tone: 'slow', text: nothing } });
    // Before a detector was first loaded the server says nothing, and neither does the row.
    expect(runsOn(linux, on())).toEqual({ help, choice: false, name: null, line: null });
    expect(runsOn(['analysis.v1'], on())).toEqual({ help: 'Which part of the server’s Mac does the detecting.', choice: true, name: null, line: null });
  });

  it('How often to look offers the four plain choices, and the current one when it is another', () => {
    expect(scheduleChoices('steady-1').map((each) => each.value)).toEqual(['gate', 'steady-1', 'steady-2', 'always-10']);
    expect(scheduleChoices('steady-2-gate').map((each) => each.value)).toEqual(['gate', 'steady-1', 'steady-2', 'always-10', 'steady-2-gate']);
    expect(scheduleChoices('gate', true)).toHaveLength(7);
  });

  const health = (state: string, extra: Partial<NonNullable<Health['analysis']>> = {}): Health => ({
    capabilities: [], streams: { main: {} as never, sub: {} as never },
    analysis: { state, since_us: 0, delay_p95_us: 400_000, runs_per_s: 1, model: 'rf-detr-nano@1', dropped_writes: 0, ...extra },
  });

  it('Now: running, behind, unavailable and why, and off; the sidebar hears only Unavailable and Behind', () => {
    const running = detectorNow([
      { name: 'Front', state: 'active', health: health('running', { runs_per_s: 5 }) },
      { name: 'Side', state: 'hidden', health: health('running', { runs_per_s: 5, delay_p95_us: 300_000 }) },
      { name: 'Barn', state: 'disabled', health: undefined },
    ], 1, true);
    expect(running).toEqual({ state: 'running', label: 'Running', words: 'On 2 cameras · about 10 looks a second in all · at most 0.4 s behind' });
    expect(detectionAttention(running)).toEqual({ count: null, level: 'none' });

    const behind = detectorNow([
      { name: 'Front', state: 'active', health: health('running') },
      { name: 'Side', state: 'active', health: health('behind') },
    ], 1, true);
    expect(behind.state).toBe('behind');
    expect(behind.words).toBe('On 2 cameras · about 2 looks a second in all · Side is 0.4 s behind');
    expect(detectionAttention(behind)).toEqual({ count: null, level: 'amber' });

    // Under ten to one place, without a trailing .0, and nothing said while it rounds to nothing (a camera barely looking).
    const slow = (runs: number) => detectorNow([{ name: 'Front', state: 'active', health: health('running', { runs_per_s: runs, delay_p95_us: null }) }], 1, true).words;
    expect(slow(2.46)).toBe('On one camera · about 2.5 looks a second in all');
    expect(slow(1)).toBe('On one camera · about 1 look a second in all');
    expect(slow(0.02)).toBe('On one camera');
    // A delay that rounds to nothing is said as under the first step, not "0.0 s".
    expect(detectorNow([{ name: 'Front', state: 'active', health: health('running', { delay_p95_us: 20_000 }) }], 1, true).words)
      .toBe('On one camera · about 1 look a second in all · less than 0.1 s behind');

    const failed = detectorNow([
      { name: 'Front', state: 'active', health: health('failed', { model: null }) },
      { name: 'Side', state: 'active', health: health('failed', { model: null }) },
    ], 1, true);
    expect(failed).toEqual({ state: 'unavailable', label: 'Unavailable', words: 'The detector isn’t running on every camera.' });
    expect(detectionAttention(failed)).toEqual({ count: null, level: 'red' });
    expect(detectorNow([{ name: 'Front', state: 'active', health: health('failed') }, { name: 'Side', state: 'active', health: health('running') }], 1, true).words)
      .toBe('The video of Front can’t be analysed.');

    // Off is the configuration's: detection turned off, whatever health says.
    expect(detectorNow([{ name: 'Front', state: 'active', health: health('paused'), enabled: false }], 1, true).state).toBe('off');
    const none = detectorNow([{ name: 'Front', state: 'active', health: undefined }], 0, true);
    expect(none).toEqual({ state: 'none', label: 'Not installed', words: 'No detector is installed.' });
    expect(detectionAttention(none)).toEqual({ count: null, level: 'none' });
  });

  it('Now: a camera that detects by itself is none of the detector’s, and with no other none is needed', () => {
    const itself = { name: 'Gate', state: 'active', health: health('running', { runs_per_s: 0, model: null, detector: { on: 'camera', name: null, reason: null } }), own: true };
    const front = { name: 'Front', state: 'active', health: health('running') };
    expect(detectorNow([front, itself], 1, true).words)
      .toBe('On one camera · about 1 look a second in all · at most 0.4 s behind · one camera detects by itself');
    // Its own failure is its page's, not the detector's.
    expect(detectorNow([front, { ...itself, health: health('failed', { model: null }) }], 1, true).state).toBe('running');
    const all = detectorNow([itself, { ...itself, name: 'Lane' }], 0, true);
    expect(all).toEqual({ state: 'unneeded', label: 'Not needed', words: 'Every camera detects by itself.' });
    expect(detectionAttention(all)).toEqual({ count: null, level: 'none' });
    expect(runsOn(['analysis.detector_place'], new Map([['gate', itself.health]])).name).toBeNull();
  });

  it('Who detects: says plainly when a camera has never sent a detection, and when its connection fails', () => {
    const now = { nowUs: 3_600_000_000, zone: 'UTC' };
    const line = (own: boolean, state: string, last: number | null = null, offered: boolean | null = true) =>
      ownDetectionLine(own, { offered, state, last_detection_us: last, unknown: 0 }, now);
    expect(line(true, 'connected')).toEqual({ tone: 'slow', text: 'This camera hasn’t sent any detections yet. Until it does, nothing is detected on it and it sends no alerts.' });
    expect(line(true, 'connected', 3_480_000_000)).toEqual({ tone: 'info', text: 'Last detection from this camera: 2 minutes ago.' });
    for (const state of ['not_offered', 'refused', 'login_refused', 'lost']) expect(line(true, state, 3_480_000_000)?.tone).toBe('slow');
    expect(line(false, 'off', null, false)?.text).toBe('This camera doesn’t send what it detects, so Spywake does it.');
    // Nothing is asked of a camera that Spywake detects for, so this may not be known; it can be chosen all the same.
    expect(line(false, 'off', null, null)).toEqual({ tone: 'info', text: 'Choose The camera and Spywake asks it whether it sends what it detects.' });
    expect(canDetectItself({ offered: null, state: 'off', last_detection_us: null, unknown: 0 })).toBe(true);
    expect(ownDetectionLine(false, undefined, now)).toBeNull();
    expect([canDetectItself({ offered: false, state: 'off', last_detection_us: null, unknown: 0 }), canDetectItself(undefined)]).toEqual([false, true]);
    expect(ownWords({ detected_by: 'camera' }, analysisFixture.value.defaults as CameraAnalysisValues)).toEqual(['Who detects: the camera']);
  });

  it('Now: slowed down says which engine and model can’t keep up, what to do, and the figures last', () => {
    const packages = [{ ...models[0], name: 'rf-detr-medium', model: 'rf-detr-medium' }, { ...models[0], name: 'rf-detr-medium-ane', model: 'rf-detr-medium' }];
    const slowed = { since_us: 0, wanted_per_s: 40, managed_per_s: 27.6 };
    const now = (model: string, compute: 'ane' | 'gpu' = 'ane') => detectorNow([
      { name: 'Front', state: 'active', health: health('running', { model, slowed }) },
      { name: 'Side', state: 'active', health: health('behind', { model, slowed, delay_p95_us: 1_200_000 }) },
    ], 2, true, { detector: { compute, model: null }, models: packages });
    expect(now('rf-detr-medium-ane@1')).toEqual({
      state: 'slowed', label: 'Slowed down',
      words: 'Detection is slowed down. The server’s Neural Engine can’t keep up with every camera on RF-DETR Medium, so each is checked less often, those with movement first. '
        + 'Choose a smaller model, or turn detection off on some cameras. On 2 cameras · about 27 of the 40 looks a second they need · Side is 1.2 s behind',
    });
    expect(now('rf-detr-medium@1').words).toContain('The server’s GPU can’t keep up');
    // A plain package runs on the GPU whatever is chosen, as on a Mac with no Neural Engine, and so does one not listed.
    expect(now('gone@1').words).toContain('The server’s GPU can’t keep up with every camera, so');
    expect(now('gone-ane@1').words).toContain('The server’s Neural Engine can’t keep up with every camera, so');
    // The GPU was just chosen, and the package for the Neural Engine runs until the plain one is loaded.
    expect(now('rf-detr-medium-ane@1', 'gpu').words).toContain('The server’s Neural Engine can’t keep up');
    expect(detectionAttention(now('rf-detr-medium-ane@1'))).toEqual({ count: null, level: 'amber' });
    // A Linux server says what it runs on.
    const linux = (on: string) => detectorNow([
      { name: 'Front', state: 'active', health: health('running', { model: 'rf-detr-medium@1', slowed, detector: { on, name: 'A name', reason: null } }) },
    ], 2, true, { detector: { compute: 'ane', model: null }, models: packages }).words;
    expect(linux('card')).toContain('The server’s graphics card can’t keep up with every camera on RF-DETR Medium');
    expect(linux('processor')).toContain('The server’s processor can’t keep up');
    // With the smallest model there is none smaller to choose.
    const small = (model: string, detector?: { on: string; name: string; reason: null }) => detectorNow([
      { name: 'Front', state: 'active', health: health('running', { model, slowed, ...(detector ? { detector } : {}) }) },
    ], 1, true, { detector: { compute: 'ane', model: null }, models: [{ ...models[0], name: 'rf-detr-small', model: 'rf-detr-small' }] }).words;
    expect(small('rf-detr-small@1', { on: 'processor', name: 'A name', reason: null }))
      .toContain('those with movement first. Turn detection off on some cameras, or use a computer with a graphics card. On one camera');
    expect(small('rf-detr-small-ane@2')).toContain('those with movement first. Turn detection off on some cameras. On one camera');
  });

  it('Now: a newer version that didn’t load is said whatever the state, after the slowed-down words, until health drops it', () => {
    const pkg = (name: string, version: string) => ({ ...models[0], name, version, model: 'rf-detr-medium' });
    const packages = [pkg('rf-detr-medium', '2026.12.2'), pkg('rf-detr-medium-ane', '2026.12.2'), pkg('rf-detr-medium-ane', '2027.1.1')];
    const now = (state: string, extra: Partial<NonNullable<Health['analysis']>> = {}, enabled = true) => detectorNow([
      { name: 'Front', state: 'active', enabled, health: health(state, { model: 'rf-detr-medium-ane@2026.12.2', failed_update: 'rf-detr-medium-ane@2027.1.1', ...extra }) },
    ], 3, true, { detector: { compute: 'ane', model: null }, models: packages });
    const words = 'Version 2027.1.1 of RF-DETR Medium didn’t load, so detection stays on 2026.12.2.';
    const running = now('running');
    expect(running).toEqual({ state: 'running', label: 'Running', warning: true, words: `${words} On one camera · about 1 look a second in all · at most 0.4 s behind` });
    expect(detectionAttention(running)).toEqual({ count: null, level: 'amber' });
    expect(now('behind')).toMatchObject({ label: 'Behind', warning: true, words: expect.stringContaining(words) });
    expect(now('waiting')).toEqual({ state: 'waiting', label: 'Waiting', warning: true, words: `${words} Front waiting for video` });
    expect(now('starting')).toEqual({ state: 'starting', label: 'Starting', warning: true, words: `${words} Starting on one camera` });
    // Both: the slowed-down sentence, this one, then the figures.
    const both = now('running', { slowed: { since_us: 0, wanted_per_s: 40, managed_per_s: 27.6 } });
    expect(both.state).toBe('slowed');
    expect(both.words).toMatch(new RegExp(`^Detection is slowed down\\..* turn detection off on some cameras\\. ${words.replaceAll('.', '\\.')} On one camera · about 27 of the 40`));
    // Unavailable stays red; with no detector at all, nothing is said to stay on.
    expect(detectionAttention(now('failed')).level).toBe('red');
    expect(now('failed').words).toBe(`The video of Front can’t be analysed. ${words}`);
    expect(now('failed', { model: null }).words).toBe('The detector isn’t running.');
    // The Neural Engine package of the version that runs on the GPU: its number would be the same.
    expect(now('running', { model: 'rf-detr-medium@2026.12.2', failed_update: 'rf-detr-medium-ane@2026.12.2' }).words)
      .toContain('The Neural Engine version of RF-DETR Medium didn’t load, so detection stays on the GPU. On one camera');
    // Gone from health, or detection off: nothing.
    for (const none of [now('running', { failed_update: null }), now('running', { failed_update: undefined }), now('running', {}, false)]) {
      expect(none.words).not.toContain('didn’t load');
      expect(none.warning).toBeUndefined();
      expect(detectionAttention(none).level).toBe('none');
    }
  });

  // Off is the configuration only, and fresh health or a check under way is never red.
  it('Off comes from the configuration, never from lingering paused health', () => {
    const front = (state: string) => ({ name: 'Front', state: 'active', health: health(state) });
    expect(detectorNow([{ ...front('paused'), enabled: true }], 1, true)).toEqual({ state: 'starting', label: 'Starting', words: 'Starting on one camera' });
    expect(detectorNow([{ ...front('running'), enabled: false }], 1, true).state).toBe('off');
  });

  it('health that shows analysis, or a check of /info under way, is never Unavailable', () => {
    const front = (state: string | null) => ({ name: 'Front', state: 'active', health: state ? health(state) : undefined, enabled: true });
    // /info hasn't caught up, but health says it runs.
    expect(detectorNow([front('running')], 1, false).state).toBe('running');
    // /info is being read again: neutral, no dot.
    const checking = detectorNow([front(null)], 1, 'checking');
    expect(checking.state).toBe('starting');
    expect(detectionAttention(checking).level).toBe('none');
    // Read, and still none, with no health: red.
    expect(detectorNow([front(null)], 1, false).state).toBe('unavailable');
  });

  it('/info is read once when the mirror shows analysis it doesn’t, and again only when that changes', async () => {
    let refreshes = 0;
    let finish: () => void = () => {};
    let changes = 0;
    const check = new AnalysisCheck(() => {
      refreshes++;
      return new Promise<void>((done) => { finish = done; });
    }, () => { changes++; });
    // Nothing installed and no health: no analysis, nothing read.
    expect(check.state(false, '', false)).toBe('no');
    expect(refreshes).toBe(0);
    // The first model installed while the page is open: /info is read, and meanwhile it is being checked, not red.
    expect(check.state(false, 'fake@1', false)).toBe('checking');
    expect(check.state(false, 'fake@1', false)).toBe('checking');
    expect(refreshes).toBe(1);
    finish();
    await Promise.resolve();
    await Promise.resolve();
    expect(changes).toBe(1);
    // Read, and /info still has no analysis: no, with no second read.
    expect(check.state(false, 'fake@1', false)).toBe('no');
    expect(refreshes).toBe(1);
    // Health that shows analysis: yes at once, and /info is read once more.
    expect(check.state(false, 'fake@1', true)).toBe('yes');
    expect(refreshes).toBe(2);
    // /info with analysis: yes, nothing read.
    expect(check.state(true, 'fake@1', false)).toBe('yes');
    expect(refreshes).toBe(2);
  });

  // Off is the configuration; an outage is a model installed and detection on, with no analysis.
  it('Off from the configuration, Unavailable without analysis, and Starting and Waiting without a dot', () => {
    const on = (state: string, extra: Partial<NonNullable<Health['analysis']>> = {}) => ({ name: 'Front', state: 'active', health: health(state, extra) });
    // Turned off on every camera, whatever health still says: Off, no dot.
    const off = detectorNow([{ ...on('running'), enabled: false }, { ...on('running'), name: 'Side', enabled: false }], 1, true);
    expect(off).toEqual({ state: 'off', label: 'Off', words: 'Detection is turned off on every camera.' });
    expect(detectionAttention(off)).toEqual({ count: null, level: 'none' });
    // A model installed, detection on, and no analysis running (analysis.v1 unadvertised, no health): red.
    const down = detectorNow([{ name: 'Front', state: 'active', health: undefined, enabled: true }], 1, false);
    expect(down).toEqual({ state: 'unavailable', label: 'Unavailable', words: 'The detector isn’t running.' });
    expect(detectionAttention(down)).toEqual({ count: null, level: 'red' });
    // Off is still Off while analysis is unavailable.
    expect(detectorNow([{ name: 'Front', state: 'active', health: undefined, enabled: false }], 1, false).state).toBe('off');
    // Starting: no health yet, or starting.
    const starting = detectorNow([on('starting'), { name: 'Side', state: 'active', health: undefined }], 1, true);
    expect(starting).toEqual({ state: 'starting', label: 'Starting', words: 'Starting on 2 cameras' });
    expect(detectionAttention(starting)).toEqual({ count: null, level: 'none' });
    // Waiting for video, with none running: neutral.
    const waiting = detectorNow([on('waiting'), { ...on('starting'), name: 'Side' }], 1, true);
    expect(waiting).toEqual({ state: 'waiting', label: 'Waiting', words: 'Front waiting for video · Side starting' });
    expect(detectionAttention(waiting)).toEqual({ count: null, level: 'none' });
    // Behind with the server's delay figure, and without one.
    expect(detectorNow([on('behind', { delay_p95_us: 2_300_000 })], 1, true).words).toBe('On one camera · about 1 look a second in all · Front is 2.3 s behind');
    expect(detectorNow([on('behind', { delay_p95_us: null })], 1, true).words).toBe('On one camera · about 1 look a second in all · Front is behind');
  });
});

describe('Starts a recording: record_classes and plain motion', () => {
  const classes = BUILTIN_CLASSES;
  const ANIMAL_KINDS = [301, 302, 303, 304, 305, 306, 307, 308];

  it('says what starts a recording in words', () => {
    expect(recordWords(null, false)).toBe('Anything recognised');
    expect(recordWords(undefined, false)).toBe('Anything recognised');
    expect(recordWords(null, true)).toBe('Anything recognised and plain motion');
    expect(recordWords([2, 1], false)).toBe('People and vehicles');
    expect(recordWords([302], false)).toBe('Only cats');
    expect(recordWords([302], true)).toBe('Cats and plain motion');
    expect(recordWords([1, 2, 306], false)).toBe('People, vehicles and mountain lions');
    expect(recordWords([], false)).toBe('Nothing recognised');
    expect(recordWords([], true)).toBe('Only plain motion');
    expect(recordClassWords([999])).toBe('only class 999');
    expect(valueWords('records', { ...analysisFixture.value.defaults, record_classes: [1], motion_records: true } as never)).toBe('people and plain motion');
    expect(valueWords('record_classes', { ...analysisFixture.value.defaults, record_classes: [] } as never)).toBe('nothing recognised');
  });

  it('a row’s keys: both of Starts a recording, both stills keys with the cadence', () => {
    expect(rowKeys('records')).toEqual(['record_classes', 'motion_records']);
    expect(rowKeys('stills')).toEqual(['preview', 'preview_every_us']);
    expect(rowKeys('schedule')).toEqual(['schedule']);
  });

  it('a camera’s own list is said among its own values and in a reset', () => {
    const defaults = analysisFixture.value.defaults as CameraAnalysisValues;
    expect(ownWords({ record_classes: [302] }, defaults)).toEqual(['Starts a recording: only cats']);
    expect(ownWords({ record_classes: null }, { ...defaults, record_classes: [1] })).toEqual(['Starts a recording: anything recognised']);
    expect(resetWords({ record_classes: [] }, defaults)).toEqual(['Starts a recording: Nothing recognised → Anything recognised']);
    expect(unknownOverrides({ record_classes: [1] })).toEqual([]);
  });

  it('the chips: anything recognised shows every class chosen, a chosen class its kinds', () => {
    const any = recordChips(null, false, classes);
    expect(any.any.pressed).toBe(true);
    expect(any.classes.map((chip) => [chip.label, chip.pressed, chip.covered])).toEqual([['People', true, true], ['Vehicles', true, true], ['Animals', true, true]]);
    expect(any.kinds.map((group) => group.parent.label)).toEqual(['People', 'Vehicles', 'Animals']);
    expect(any.kinds.flatMap((group) => group.chips).every((chip) => chip.pressed && chip.covered)).toBe(true);
    expect(any.kinds[0].chips.map((chip) => chip.label)).toEqual(['Cyclists', 'Motorcyclists', 'Other people']);
    expect(any.kinds[1].chips.map((chip) => chip.label)).toEqual(['Cars', 'Bicycles', 'Motorcycles', 'Buses', 'Trucks', 'Other vehicles']);
    expect(any.kinds[2].chips.at(-1)).toMatchObject({ key: '300', label: 'Other animals' });
    expect(any.motion).toMatchObject({ key: 'motion', label: 'Plain motion', pressed: false });

    const animals = recordChips([3], true, classes);
    expect(animals.any.pressed).toBe(false);
    expect(animals.classes.map((chip) => chip.pressed)).toEqual([false, false, true]);
    expect(animals.classes[2].covered).toBe(false);
    expect(animals.kinds[2].chips.every((chip) => chip.pressed && chip.covered)).toBe(true);
    expect(animals.motion.pressed).toBe(true);

    const cats = recordChips([302], false, classes);
    expect(cats.classes.map((chip) => chip.pressed)).toEqual([false, false, false]);
    expect(cats.kinds[2].chips.filter((chip) => chip.pressed).map((chip) => [chip.label, chip.covered])).toEqual([['Cats', false]]);
    // Unknown is never offered.
    expect([...any.classes, ...any.kinds.flatMap((group) => group.chips)].some((chip) => chip.key === '0')).toBe(false);
  });

  it('a press: anything and nothing turn into each other, plain motion is its own key', () => {
    expect(recordPress(null, false, 'any', classes)).toEqual({ record_classes: [] });
    expect(recordPress([], false, 'any', classes)).toEqual({ record_classes: null });
    expect(recordPress([1, 2], false, 'any', classes)).toEqual({ record_classes: null });
    expect(recordPress([1], false, 'motion', classes)).toEqual({ motion_records: true });
    expect(recordPress([1], true, 'motion', classes)).toEqual({ motion_records: false });
  });

  it('Other animals (300) keeps a plain Animal recording when kinds are taken away, checked after each edit', () => {
    const plain = (record: readonly number[] | null) => recordsClass(record, 3);
    // Anything recognised: everything records.
    let record: readonly number[] | null = null;
    expect(plain(record)).toBe(true);
    // Cats taken away from Anything: the other classes, Animals' other kinds and Other animals.
    record = recordPress(record, false, '302', classes).record_classes as number[];
    expect(record).toEqual([1, 2, 300, ...ANIMAL_KINDS.filter((code) => code !== 302)]);
    expect(plain(record)).toBe(true);
    expect(recordsClass(record, 302)).toBe(false);
    expect(recordWords(record, false)).toBe('People, vehicles and animals except cats');
    // Cats back: every part chosen is Animals again.
    record = recordPress(record, false, '302', classes).record_classes as number[];
    expect(record).toEqual([1, 2, 3]);
    expect(plain(record)).toBe(true);
    // Other animals taken away from Animals: the named kinds only, and a plain Animal no longer records.
    record = recordPress(record, false, '300', classes).record_classes as number[];
    expect(record).toEqual([1, 2, ...ANIMAL_KINDS]);
    expect(plain(record)).toBe(false);
    expect(recordsClass(record, 302)).toBe(true);
    // Every named kind chosen without Other animals stays a list of kinds; Other animals added folds it into Animals.
    expect(recordPress(ANIMAL_KINDS.filter((code) => code !== 301), false, '301', classes)).toEqual({ record_classes: ANIMAL_KINDS });
    record = recordPress(record, false, '300', classes).record_classes as number[];
    expect(record).toEqual([1, 2, 3]);
    // A class taken away from Anything: the other classes, Animals with a plain Animal.
    record = recordPress(null, false, '2', classes).record_classes as number[];
    expect(record).toEqual([1, 3]);
    expect(plain(record)).toBe(true);
    // Only Other animals.
    record = recordPress([], false, '300', classes).record_classes as number[];
    expect(record).toEqual([300]);
    expect(plain(record)).toBe(true);
    expect(recordsClass(record, 302)).toBe(false);
    expect(recordWords(record, false)).toBe('Only other animals');
    expect(recordsClass([], 3)).toBe(false);
  });

  it('a press on a class or a kind: in code order, a covered one takes apart what covers it', () => {
    // Taking a class away from anything recognised leaves the other classes.
    expect(recordPress(null, false, '1', classes)).toEqual({ record_classes: [2, 3] });
    // Taking a kind away from anything recognised: the other classes, and the class's other kinds.
    expect(recordPress(null, false, '302', classes)).toEqual({ record_classes: [1, 2, 300, ...ANIMAL_KINDS.filter((code) => code !== 302)] });
    // Taking a kind away from its chosen class: the class's other kinds.
    expect(recordPress([1, 3], false, '303', classes)).toEqual({ record_classes: [1, 300, ...ANIMAL_KINDS.filter((code) => code !== 303)] });
    expect(recordPress([1, 2], false, '1', classes)).toEqual({ record_classes: [2] });
    expect(recordPress([2], false, '1', classes)).toEqual({ record_classes: [1, 2] });
    expect(recordPress([], false, '302', classes)).toEqual({ record_classes: [302] });
    expect(recordPress([302], false, '302', classes)).toEqual({ record_classes: [] });
    // Adding a class drops its kinds; every kind chosen is the class.
    expect(recordPress([1, 300, 302, 303], false, '3', classes)).toEqual({ record_classes: [1, 3] });
    expect(recordPress([300, ...ANIMAL_KINDS.filter((code) => code !== 308)], false, '308', classes)).toEqual({ record_classes: [3] });
  });

  it('a covered kind turned off is off, even when the list also holds it', () => {
    // [3, 302] (a hand-written or older list): Cats shows pressed and covered; pressing it takes Cats away.
    expect(recordPress([3, 302], false, '302', classes)).toEqual({ record_classes: [300, ...ANIMAL_KINDS.filter((code) => code !== 302)] });
    expect(recordPress([1, 3, 300], false, '300', classes)).toEqual({ record_classes: [1, ...ANIMAL_KINDS] });
    const after = recordPress([3, 302], false, '302', classes).record_classes as number[];
    expect(recordsClass(after, 302)).toBe(false);
    expect(recordsClass(after, 3)).toBe(true);
  });

  it('the PUT carries record_classes, null for anything recognised', () => {
    const value = analysisFixture.value as AnalysisSettings;
    expect(analysisPut(value, false).defaults.record_classes).toBeNull();
    expect(analysisPut({ ...value, defaults: { ...value.defaults, record_classes: [1] } }, false).defaults.record_classes).toEqual([1]);
  });

  it('through the writer: a camera’s own list is written with the opt-in, and Use Default removes both keys', async () => {
    const server = new Server();
    const writer = ownWriter(server);
    expect((await writer.save(writer.begin(), ownChange({ record_classes: [302] }))).kind).toBe('saved');
    expect(server.own.value.record_classes).toEqual([302]);
    expect((await writer.save(writer.begin(), ownChange({ motion_records: true }))).kind).toBe('saved');
    expect(server.ownPuts.at(-1)?.body).toMatchObject({ record_classes: [302], motion_records: true });
    expect((await writer.save(writer.begin(), useDefaultChange(rowKeys('records')))).kind).toBe('saved');
    expect(server.own.value).toEqual({ schedule: 'gate', preview_every_us: 30_000_000 });
  });

  it('through the writer: the defaults’ list is kept by a write about another field, and written by its own', async () => {
    const server = new Server();
    server.analysis_.value.defaults.record_classes = [1, 2];
    const writer = analysisWriter(server);
    expect((await writer.save(writer.begin(), defaultsChange({ schedule: 'gate' }))).kind).toBe('saved');
    expect(server.analysis_.value.defaults.record_classes).toEqual([1, 2]);
    expect((await writer.save(writer.begin(), defaultsChange({ record_classes: null }))).kind).toBe('saved');
    expect(server.analysis_.value.defaults.record_classes).toBeNull();
  });
});

describe('a chip press works from the value the person saw', () => {
  const say = (own: CameraAnalysis) => JSON.stringify(own.record_classes ?? null);
  /** The picker as the camera page drives it: an edit begun as it opens, and each press saved from the row's edit. */
  function picker(server: Server) {
    const writer = ownWriter(server);
    const editor = new AnalysisEditor(writer, () => true, () => {});
    const shown = () => ({
      record: (writer.shown?.value.record_classes ?? null) as readonly number[] | null,
      motion: (writer.shown?.value.motion_records ?? false) as boolean,
    });
    const begin = () => editor.start('records', { baseline: writer.begin() });
    const edit = new RecordEdit({
      save: (patch) => editor.save('records', ownChange(patch, recordDepends(patch)), say),
      begin,
      shown,
      classes: () => BUILTIN_CLASSES,
    });
    begin();
    return { writer, editor, edit };
  }

  it('a change made elsewhere after it opened: the press is a conflict, and no list from the new value is written', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { writer, editor, edit } = picker(server);
    // Another admin sets Nothing recognised while the picker shows Anything recognised.
    server.own = { version: 3, value: { record_classes: [] } };
    writer.observe({ version: 3, value: server.own.value });
    // Cats pressed, meant as "everything but cats", and People queued behind it.
    edit.press('302');
    edit.press('1');
    expect(edit.held.record).toEqual([1, 2, 300, 301, 303, 304, 305, 306, 307, 308]);
    await edit.settled();
    expect(server.ownPuts).toHaveLength(0);
    expect(server.own.value.record_classes).toEqual([]);
    expect(editor.lines.get('records')?.text).toMatch(/^Changed on another device a moment ago/);
    // The press waiting behind it is dropped, and the picker shows what the server has, so the next press means what
    // it shows.
    expect(edit.held).toEqual({ record: [], motion: false });
    edit.press('302');
    await edit.settled();
    expect(server.own.value.record_classes).toEqual([302]);
    expect(server.ownPuts).toHaveLength(1);
  });

  it('two quick presses, the first applied but its answer lost: the second is stopped, and the row says the answer didn’t come', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { editor, edit } = picker(server);
    server.lose = true;
    edit.press('1');
    edit.press('2');
    await edit.settled();
    // No reply isn't a save as expected: the press behind it waits for the person, who sees the server's values.
    expect(server.ownPuts.map((put) => put.body.record_classes)).toEqual([[2, 3]]);
    expect(server.own.value.record_classes).toEqual([2, 3]);
    expect(edit.held.record).toEqual([2, 3]);
    expect(edit.stopped).toBe(true);
    expect(editor.lines.get('records')?.tone).toBe('bad');
  });

  it('a first PUT that never arrives stops the presses behind it, and the row says so', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { editor, edit } = picker(server);
    // The first PUT is refused at the door: the read after it finds nothing changed.
    const put = server.putCameraAnalysis;
    server.putCameraAnalysis = async (id, body, match, fields) => {
      server.putCameraAnalysis = put;
      server.ownPuts.push({ body: structuredClone(body), preview: true, match });
      return { ok: false, kind: 'network', message: 'Never arrived.' };
    };
    edit.press('1');
    edit.press('2');
    await edit.settled();
    expect(server.ownPuts).toHaveLength(1);
    expect(server.own.value.record_classes).toBeNull();
    // The picker shows the server's values, and the row's line says why the presses weren't made.
    expect(edit.held.record).toBeNull();
    expect(edit.stopped).toBe(true);
    expect(editor.lines.get('records')?.tone).toBe('bad');
    expect(editor.lines.get('records')?.text).toBeTruthy();
  });

  it('plain motion turned on elsewhere, then Cats and Plain motion pressed: a conflict, nothing sent, and the press behind it stops with the row saying why', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { writer, editor, edit } = picker(server);
    // Another admin turns plain motion on for this camera while the picker shows it off.
    server.own = { version: 3, value: { record_classes: null, motion_records: true } };
    writer.observe({ version: 3, value: server.own.value });
    edit.press('302');
    edit.press('motion');
    await edit.settled();
    // The class press depends on both of the row's keys: the change elsewhere is the row's conflict, never a save that
    // quietly keeps it, and the Plain motion press behind it is not made.
    expect(server.ownPuts).toHaveLength(0);
    expect(server.own.value).toEqual({ record_classes: null, motion_records: true });
    expect(editor.lines.get('records')?.text).toMatch(/^Changed on another device a moment ago/);
    expect(edit.stopped).toBe(true);
    expect(edit.held).toEqual({ record: null, motion: true });
    // A press from what it shows now is saved.
    edit.press('motion');
    await edit.settled();
    expect(server.own.value).toEqual({ record_classes: null, motion_records: false });
    expect(edit.stopped).toBe(false);
  });

  it('a press behind a save that succeeded still applies, from the new baseline', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { edit } = picker(server);
    edit.press('1');
    edit.press('motion');
    await edit.settled();
    expect(server.ownPuts.map((put) => put.body)).toEqual([{ record_classes: [2, 3] }, { record_classes: [2, 3], motion_records: true }]);
    expect(edit.held).toEqual({ record: [2, 3], motion: true });
    expect(edit.stopped).toBe(false);
  });

  it('closed with a press out: the presses waiting are dropped and no edit begins after it', async () => {
    const server = new Server();
    server.own = { version: 2, value: { record_classes: null } };
    const { editor, edit } = picker(server);
    edit.press('1');
    edit.press('2');
    edit.close();
    editor.end('records');
    await edit.settled();
    expect(server.ownPuts).toHaveLength(1);
    expect(server.own.value.record_classes).toEqual([2, 3]);
  });
});

describe('Full-size stills cap opt-in (?fields=timed_stills)', () => {
  it('sends timed_stills_max_bytes only with timed_stills opt-in; a write without it never sends the cap', () => {
    const value = { ...(analysisFixture.value as AnalysisSettings), timed_stills_max_bytes: 150_000_000_000 };
    expect(analysisPut(value, true)[TIMED_CAP]).toBe(150_000_000_000);
    expect(TIMED_CAP in analysisPut(value, false)).toBe(false);
  });

  it('writes timed_stills_max_bytes with ?fields=timed_stills through the analysis adapter and never sends timed_stills on camera analysis', async () => {
    const sent: { path: string; fields: readonly AnalysisField[]; body: unknown }[] = [];
    const value = { ...(analysisFixture.value as AnalysisSettings), timed_stills_max_bytes: 100_000_000_000 };
    let current = { version: 1, value };
    const client: AnalysisClient = {
      analysis: async () => ok({ id: analysisFixture.id, ...structuredClone(current) }),
      putAnalysis: async (body, _match, fields) => {
        sent.push({ path: '/analysis', fields: [...fields], body: structuredClone(body) });
        current = { version: current.version + 1, value: { ...current.value, ...body } };
        return ok({ id: analysisFixture.id, ...structuredClone(current) });
      },
      cameraAnalysis: async () => ok({ id: CAMERA, version: 1, value: {} }),
      putCameraAnalysis: async (_id, body, _match, fields) => {
        sent.push({ path: '/camera', fields: [...fields], body: structuredClone(body) });
        return ok({ id: CAMERA, version: 2, value: body });
      },
    };
    const writer = new ItemWriter(analysisAdapter(client, () => null, () => true), context, current);
    expect((await writer.save(writer.begin(), timedStillsSpaceChange(50_000_000_000))).kind).toBe('saved');
    expect(sent[0].fields).toEqual(['preview', 'record_classes', 'timed_stills', 'search']);
    expect((sent[0].body as PutAnalysisSettings).timed_stills_max_bytes).toBe(50_000_000_000);

    // From a server without full-size stills: never sends timed_stills_max_bytes.
    const without = new ItemWriter(analysisAdapter(client, () => null, () => false), context, current);
    expect((await without.save(without.begin(), stillsSpaceChange(30_000_000_000))).kind).toBe('saved');
    expect(sent[1].fields).toEqual(['preview', 'record_classes', 'search']);
    expect('timed_stills_max_bytes' in (sent[1].body as PutAnalysisSettings)).toBe(false);

    // Camera analysis never asks for timed_stills.
    const camWriter = new ItemWriter(cameraAnalysisAdapter(client, CAMERA, () => null), context, { version: 1, value: {} });
    expect((await camWriter.save(camWriter.begin(), ownChange({ motion_records: true }))).kind).toBe('saved');
    expect(sent[2].fields).toEqual(['preview', 'record_classes']);
  });
});
