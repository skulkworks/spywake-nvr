// Settings → Server → Settings file: importing a settings file. One server dry run and one
// commit: `POST /config/import-preview` against the configuration ETag the person is looking at, then `PUT
// /configuration` with the same ETag. A 412 on either reads the version again and previews again, so the person decides
// on what the server has now. The file goes only to those two requests: it is never kept, logged or put in a URL. Plain TypeScript, tested against fixtures.
import type { ImportChanges, ImportItemChange, ImportPart, ImportPreview, RetentionEstimate } from '../../lib/sw/api';
import { actionKey, describe, type Result } from '../../lib/sw/control';
import { answered, unclearFailure, type EngineContext, Lifetime, UNCLEAR_MS } from './engine';
import { ESTIMATE_MS, nothingGoes } from './retention';
import { EXPORT_SCHEMA } from './server';
import { capital, namesText } from '../words';

/** The largest settings file the server takes (api.md: 2 MiB; 413 `too_large` beyond). It isn't sent when larger. */
export const IMPORT_MAX_BYTES = 2 * 1024 * 1024;
const UNREADABLE = 'This isn’t a settings file this server can read.';
const TOO_LARGE = 'This file is larger than a settings file can be (2 MB).';

/** The three requests an import makes. `Control` has them; the tests give their own. */
export type BackupClient = {
  readonly configuration: (schema: number, signal?: AbortSignal) => Promise<Result<string>>;
  readonly importPreview: (body: string, match: string, key: string, signal?: AbortSignal) => Promise<Result<ImportPreview>>;
  readonly putConfiguration: (body: string, match: string, signal?: AbortSignal) => Promise<Result<string>>;
};

/** What checking a file comes to: its preview, or why there is none. */
export type Checked =
  | { readonly kind: 'preview'; readonly preview: ImportPreview; readonly match: string; readonly again: boolean }
  | { readonly kind: 'unreadable'; readonly text: string }
  | { readonly kind: 'failed'; readonly text: string }
  /** No answer, twice with the same key. */
  | { readonly kind: 'unanswered' }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'offline' }
  | { readonly kind: 'stopped' };

/** What Replace Settings comes to. */
export type Committed =
  | { readonly kind: 'imported' }
  /** The settings moved since the preview: `next` is the fresh preview to ask again with. */
  | { readonly kind: 'stale'; readonly next: Checked }
  | { readonly kind: 'refused'; readonly text: string }
  | { readonly kind: 'unreadable'; readonly text: string }
  /**
   * No answer: it isn't known whether the file was imported. The server imports in a task of its own, so a version read
   * now can't settle it; only a fresh preview (`checkFile` again) shows what the server has.
   */
  | { readonly kind: 'unclear' }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'offline' }
  | { readonly kind: 'stopped' };

type Failure = Exclude<Result<unknown>, { ok: true }>;

const FOREVER = new Lifetime();

function lifeOf(context: EngineContext): Lifetime {
  return context.lifetime?.() ?? FOREVER;
}

function blockedNow(context: EngineContext, life: Lifetime): { readonly kind: 'stopped' } | { readonly kind: 'offline' } | null {
  if (!life.alive || context.allowed?.() === false) return { kind: 'stopped' };
  if (!context.connected()) return { kind: 'offline' };
  return null;
}

const statusOf = (result: Failure) => (result.kind === 'network' ? undefined : result.status);

/** Reads the configuration's ETag, which every import request is made against. */
async function versionOf(client: BackupClient, context: EngineContext, life: Lifetime): Promise<Result<string>> {
  const read = await answered((signal) => client.configuration(EXPORT_SCHEMA, signal), context.timeoutMs ?? UNCLEAR_MS, life.signal);
  if (!read.ok) return read;
  const tag = read.headers.get('ETag');
  if (!tag) return { ok: false, kind: 'protocol', message: 'The server’s settings came without their version.' };
  return { ...read, value: tag };
}

function failedRead(context: EngineContext, result: Failure): Checked {
  if (statusOf(result) === 403) {
    context.forbidden?.();
    return { kind: 'forbidden' };
  }
  if (unclearFailure(result)) return { kind: 'unanswered' };
  return { kind: 'failed', text: `The server’s settings couldn’t be read: ${describe(result)}` };
}

/**
 * Checks `body` before it is imported: reads the version the person is looking at, then asks what importing it would change, waiting as long as a retention estimate can take. A preview's own 412 reads the
 * version again and previews once more with a new key. No answer repeats once with the same key. Nothing is sent while the server isn't answering.
 */
export async function checkFile(client: BackupClient, context: EngineContext, body: string, again = false): Promise<Checked> {
  if (new TextEncoder().encode(body).length > IMPORT_MAX_BYTES) return { kind: 'unreadable', text: TOO_LARGE };
  const life = lifeOf(context);
  for (let attempt = 0; attempt < 2; attempt++) {
    const stop = blockedNow(context, life);
    if (stop) return stop;
    const version = await versionOf(client, context, life);
    if (!life.alive) return { kind: 'stopped' };
    if (!version.ok) return failedRead(context, version);
    const match = version.value;

    const key = actionKey();
    let result: Result<ImportPreview> | null = null;
    for (let send = 0; send < 2; send++) {
      const now = blockedNow(context, life);
      if (now) return now;
      // A preview carries the retention estimate, which can take as long as one asked for itself.
      result = await answered((signal) => client.importPreview(body, match, key, signal), ESTIMATE_MS, life.signal);
      if (!life.alive) return { kind: 'stopped' };
      if (result.ok || !unclearFailure(result)) break;
    }
    if (!result) return { kind: 'unanswered' };
    if (result.ok) return { kind: 'preview', preview: result.value, match, again };
    const status = statusOf(result);
    if (status === 412) continue;
    if (status === 403) {
      context.forbidden?.();
      return { kind: 'forbidden' };
    }
    if (status === 413) return { kind: 'unreadable', text: TOO_LARGE };
    if (status === 400) return { kind: 'unreadable', text: UNREADABLE };
    if (status === 422) return { kind: 'unreadable', text: `This file can’t be imported: ${describe(result)}` };
    if (unclearFailure(result)) return { kind: 'unanswered' };
    return { kind: 'failed', text: `The server didn’t check the file: ${describe(result)}` };
  }
  return { kind: 'failed', text: 'The server’s settings changed twice while the file was being checked. Try again.' };
}

/**
 * Replace Settings: `PUT /configuration` with the version the preview was made against. A 412 makes a fresh preview to
 * ask again. No answer is unclear, and nothing more is read here.
 */
export async function commitFile(client: BackupClient, context: EngineContext, body: string, match: string): Promise<Committed> {
  const life = lifeOf(context);
  const stop = blockedNow(context, life);
  if (stop) return stop;
  const result = await answered((signal) => client.putConfiguration(body, match, signal), context.timeoutMs ?? UNCLEAR_MS, life.signal);
  if (!life.alive) return { kind: 'stopped' };
  if (result.ok) return { kind: 'imported' };
  const status = statusOf(result);
  if (status === 412) return { kind: 'stale', next: await checkFile(client, context, body, true) };
  if (status === 403) {
    context.forbidden?.();
    return { kind: 'forbidden' };
  }
  if (status === 413) return { kind: 'unreadable', text: TOO_LARGE };
  if (status === 400) return { kind: 'unreadable', text: UNREADABLE };
  if (unclearFailure(result)) return { kind: 'unclear' };
  return { kind: 'refused', text: `The server didn’t import the file: ${describe(result)}` };
}

// --- The preview in words ------------------------------------------------------------------------------------------

type SummaryLine = { readonly id: string; readonly title: string; readonly text: string };

export type ImportSummary = {
  readonly changes: readonly SummaryLine[];
  /** The file has the server's settings as they are now: nothing changes and nothing blocks it. */
  readonly matches: boolean;
  /** True while there are blockers: Replace Settings is unavailable. */
  readonly blocked: boolean;
  readonly blockers: readonly string[];
  readonly warnings: readonly string[];
  /** Each login whose password is asked for once the import is done. */
  readonly passwords: readonly SummaryLine[];
  /** The retention impact: an estimate when something goes, unknown when the server sent none, or none. */
  readonly retention: { readonly kind: 'estimate'; readonly estimate: RetentionEstimate } | { readonly kind: 'unknown' } | { readonly kind: 'none' };
};

type SummaryNames = {
  /** A camera's name on this server, by ID. */
  readonly cameraName: (id: string) => string;
  /** How many cameras this server has now. */
  readonly cameraCount: number;
};

const NUMBER_WORDS = ['no', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine', 'ten'];
const counted = (count: number, one: string, many: string) => `${NUMBER_WORDS[count] ?? count.toLocaleString('en-GB')} ${count === 1 ? one : many}`;
const quoted = (names: readonly string[]) => namesText(names.map((name) => `“${name}”`));

const PART_WORDS: Record<ImportPart, string> = {
  name: 'name', state: 'state', connection: 'connection', login: 'login', preset: 'preset', recording: 'recording',
  retention: 'retention', video: 'video', detection: 'detection', zones: 'zones', masks: 'masks', directory: 'folder',
  purpose: 'purpose', reserve: 'reserve', username: 'username', polygon: 'outline', classes: 'classes',
  applies_to: 'which cameras it applies to', model: 'model', compute: 'where it runs', defaults: 'defaults',
  text_overlays: 'camera text', stills_space: 'space for stills', left_objects: 'left-object watching', search: 'search in words',
};
const partsText = (parts: readonly ImportPart[]) => namesText(parts.map((part) => PART_WORDS[part] ?? part));

/** "Adds “A”. Changes “B”. Removes “C”." for a list of items. */
function itemsText(items: readonly ImportItemChange[]): string {
  const of = (change: ImportItemChange['change']) => items.filter((item) => item.change === change).map((item) => item.name);
  const out: string[] = [];
  const added = of('added');
  const changed = of('changed');
  const removed = of('removed');
  if (added.length) out.push(`Adds ${quoted(added)}.`);
  if (changed.length) out.push(`Changes ${quoted(changed)}.`);
  if (removed.length) out.push(`Removes ${quoted(removed)}.`);
  return out.join(' ');
}

/** Cameras: what is added and removed, each changed camera's parts (cameras alike in one sentence), and how many stay. */
function camerasText(changes: ImportChanges, names: SummaryNames): string | null {
  const cameras = changes.cameras;
  const added = cameras.filter((camera) => camera.change === 'added');
  const removed = cameras.filter((camera) => camera.change === 'removed');
  const addedIds = new Set(added.map((camera) => camera.id));
  // Each existing camera that changes: its own parts, then its zones and masks.
  const touched = new Map<string, { name: string; parts: ImportPart[]; zones: number; masks: number }>();
  const entry = (id: string, name: string) => {
    let found = touched.get(id);
    if (!found) touched.set(id, found = { name, parts: [], zones: 0, masks: 0 });
    return found;
  };
  for (const camera of cameras) {
    if (camera.change !== 'changed') continue;
    entry(camera.id, camera.name).parts.push(...camera.parts.filter((part) => part !== 'zones' && part !== 'masks'));
  }
  const loose = { zones: 0, masks: 0 };
  for (const [list, key] of [[changes.zones, 'zones'], [changes.masks, 'masks']] as const) {
    for (const item of list) {
      const id = item.camera_id;
      if (!id) loose[key]++;
      else if (!addedIds.has(id)) entry(id, names.cameraName(id))[key]++;
    }
  }
  const out: string[] = [];
  if (added.length) out.push(`Adds ${quoted(added.map((camera) => camera.name))}.`);
  if (removed.length) out.push(`Removes ${quoted(removed.map((camera) => camera.name))}.`);
  // Cameras with the same words share one sentence, in the order they first appear.
  const groups = new Map<string, string[]>();
  for (const { name, parts, zones, masks } of touched.values()) {
    const words = [
      ...(parts.length ? [partsText(parts)] : []),
      ...(zones ? [counted(zones, 'zone', 'zones')] : []),
      ...(masks ? [counted(masks, 'mask', 'masks')] : []),
    ];
    const text = words.length ? namesText(words) : 'changes';
    groups.set(text, [...(groups.get(text) ?? []), name]);
  }
  for (const [text, group] of groups) out.push(`${namesText(group)}: ${text}.`);
  if (loose.zones || loose.masks) {
    out.push(`${capital(namesText([
      ...(loose.zones ? [counted(loose.zones, 'zone', 'zones')] : []),
      ...(loose.masks ? [counted(loose.masks, 'mask', 'masks')] : []),
    ]))} change.`);
  }
  if (!out.length) return null;
  const other = names.cameraCount - touched.size - removed.length;
  if (other === 1) out.push(touched.size + removed.length ? 'The other one stays as it is.' : 'The camera stays as it is.');
  else if (other > 1) out.push(`The other ${other.toLocaleString('en-GB')} stay as they are.`);
  return out.join(' ');
}

function viewingText(changes: ImportChanges): string | null {
  if (changes.viewing && changes.camera_order) return 'Viewing and the camera order change.';
  if (changes.viewing) return 'Viewing changes.';
  if (changes.camera_order) return 'The camera order changes.';
  return null;
}

/** "This file has stills settings …" for fields a server ignores, and a folder that is checked when imported. */
function warningsText(preview: ImportPreview): string[] {
  const out: string[] = [];
  const add = (text: string) => { if (!out.includes(text)) out.push(text); };
  for (const warning of preview.warnings) {
    if (warning.code === 'ignored_field') {
      add(/preview/.test(warning.field)
        ? 'This file has stills settings this server doesn’t use yet. They’re left out.'
        : 'This file has settings this server doesn’t use yet. They’re left out.');
    } else if (warning.code === 'checked_when_imported') {
      const id = /^storage\.([^.]+)\./.exec(warning.field)?.[1];
      const location = id ? preview.changes.locations.find((item) => item.id === id) : undefined;
      add(location
        ? `“${location.name}”’s folder is checked when the file is imported: its drive has to be connected then.`
        : 'A folder in this file is checked when the file is imported: its drive has to be connected then.');
    } else {
      add(warning.message);
    }
  }
  return out;
}

/** The preview in the import sheet's words. */
export function importSummary(preview: ImportPreview, names: SummaryNames): ImportSummary {
  const changes = preview.changes;
  const lines: SummaryLine[] = [];
  const cameras = camerasText(changes, names);
  if (cameras) lines.push({ id: 'cameras', title: 'Cameras', text: cameras });
  if (changes.presets.length) lines.push({ id: 'presets', title: 'Presets', text: itemsText(changes.presets) });
  if (changes.defaults.length) lines.push({ id: 'defaults', title: 'Defaults', text: `Changes ${partsText(changes.defaults)}.` });
  if (changes.locations.length) lines.push({ id: 'locations', title: 'Storage', text: itemsText(changes.locations) });
  if (changes.logins.length) lines.push({ id: 'logins', title: 'Camera logins', text: itemsText(changes.logins) });
  if (changes.detection.length) lines.push({ id: 'detection', title: 'Detection', text: `Changes ${partsText(changes.detection)}.` });
  const viewing = viewingText(changes);
  if (viewing) lines.push({ id: 'viewing', title: 'Viewing and camera order', text: viewing });
  if (changes.backup) lines.push({ id: 'backup', title: 'Backup', text: 'Which events are copied, or where to, changes. Copies already made stay.' });
  // Only a file the server would take as it is can match it: a blocked one says only what blocks it. What a file
  // leaves as it is goes beside real changes only, so a blocked file without any has no What changes.
  const matches = !lines.length && !preview.blockers.length;
  if (matches) {
    lines.push({ id: 'nothing', title: 'Nothing changes', text: 'This file has the server’s settings as they are now.' });
  } else if (lines.length && !viewing && (changes.kept.includes('viewing') || changes.kept.includes('camera_order'))) {
    lines.push({ id: 'viewing', title: 'Viewing and camera order', text: 'Not in this file, so they stay as they are.' });
  }

  // A camera the file adds isn't on the server yet: its name is the file's.
  const fromFile = new Map(changes.cameras.map((camera) => [camera.id, camera.name]));
  const cameraName = (id: string) => fromFile.get(id) ?? names.cameraName(id);
  const passwords = preview.passwords.map((login): SummaryLine => {
    const cameraNames = login.camera_ids.map(cameraName);
    const waits = cameraNames.length
      ? `${namesText(cameraNames)} can’t connect until ${login.new ? 'its password is' : 'it’s'} entered.`
      : 'No camera uses it yet.';
    return {
      id: login.credential_id,
      title: login.name,
      text: `${login.new ? 'New on this server.' : 'This server has it without a password.'} ${waits} You’re asked for it once the import is done.`,
    };
  });

  const estimate = preview.retention ?? null;
  const retention: ImportSummary['retention'] = estimate
    ? nothingGoes(estimate) ? { kind: 'none' } : { kind: 'estimate', estimate }
    : { kind: 'unknown' };

  return {
    changes: lines,
    matches,
    blocked: preview.blockers.length > 0,
    blockers: preview.blockers.map((blocker) => (blocker.name ? `“${blocker.name}”: ${blocker.message}` : blocker.message)),
    warnings: warningsText(preview),
    passwords,
    retention,
  };
}
