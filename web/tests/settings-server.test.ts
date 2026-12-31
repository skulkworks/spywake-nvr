// Settings → Server, This device and Account: the
// export schema by capability, About and Health in words, Restart's "Restarting…" until /status shows a newer start,
// the import preview's words, the import's preview, commit and fresh preview after a 412, an older server's plain
// confirm, the passwords asked for afterwards, a viewer's cameras from the grants joined to the catalog, and the grid
// layout's summary. Plain TypeScript against fixtures: no browser, no server.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Health, ImportPreview, Info, Status, StreamHealth } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import { checkFile, commitFile, importSummary, IMPORT_MAX_BYTES, type BackupClient } from '../src/ui/settings/backup';
import { Lifetime, type EngineContext } from '../src/ui/settings/engine';
import { measuredHold, noteHold } from '../src/ui/measured-hold';
import { grantedCameras, gridSummary, holdHelp } from '../src/ui/settings/device-page';
import { get } from 'svelte/store';
import { Restart, RESTART_POLL_MS, RESTART_WAIT_MS, restartLine, type RestartState } from '../src/ui/settings/restart';
import { BACKUP_HELP, exportFileName, healthRows, macRows, outsideTestLine, runningFor, SCHEMA_WORDS, startedSince, versionText } from '../src/ui/settings/server';

describe('outside access test', () => {
  it.each([
    ['ok', 'info', 'Works. This server answered on its public address.'],
    ['refused', 'bad', "Couldn't connect. Check the router forwards port 50444 to the server's computer. Some routers don't let devices at home use the public address; if so, try your phone with Wi-Fi off."],
    ['timed_out', 'bad', "Couldn't connect. Check the router forwards port 50444 to the server's computer. Some routers don't let devices at home use the public address; if so, try your phone with Wi-Fi off."],
    ['certificate', 'bad', "The certificate for this address isn't ready yet. Try again in a few minutes."],
    ['other_server', 'bad', 'Something else answered on this address and port.'],
  ] as const)('explains %s using the effective port', (result, tone, text) => {
    expect(outsideTestLine(result, 50444)).toEqual({ tone, text });
  });
});

// --- Fixtures -----------------------------------------------------------------------------------------------------

const ok = <T>(value: T, headers: Record<string, string> = {}): Result<T> => ({ ok: true, value, headers: new Headers(headers), status: 200 });
const api = (status: number, code: string, extra: Record<string, unknown> = {}): Result<never> =>
  ({ ok: false, kind: 'api', code: code as never, error: { code, message: `Server says ${code}.`, ...extra }, status });
const network: Result<never> = { ok: false, kind: 'network', message: 'The server could not be reached.' };

function stream(state: StreamHealth['state'], since: number): StreamHealth {
  return { state, since_us: since, current_video: [], probe: {} as StreamHealth['probe'], reconnects: 0, warnings: [] };
}
function health(main: StreamHealth, sub: StreamHealth): Health {
  return { capabilities: [], streams: { main, sub } };
}
function status(at: number, cameras: Health[] = [], components: Record<string, string> = {}, extra: Partial<Status> = {}): Status {
  return {
    at_us: at, uptime_us: at - 1_000_000_000, cpu_percent: 1, memory_bytes: 1, index_bytes: 1,
    recovery: { state: 'idle', checked: 0 }, components: { recorder: 'running', storage: 'ready', index: 'ready', ingest: 'ready', ...components },
    cameras: cameras.map((value, i) => ({ id: `cam-${i + 1}`, version: 1, value })), storage: [], ...extra,
  };
}

function preview(extra: Partial<ImportPreview> = {}): ImportPreview {
  return {
    configuration_version: 7, schema_version: 2, blockers: [], warnings: [], passwords: [],
    changes: { cameras: [], presets: [], defaults: [], detection: [], locations: [], logins: [], zones: [], masks: [], viewing: false, camera_order: false, kept: ['notifications', 'people'] },
    ...extra,
  };
}

/** An engine context whose socket and permission the test sets. */
function engine(): EngineContext & { up: boolean; admin: boolean; life: Lifetime; refused: number } {
  const state = {
    up: true, admin: true, life: new Lifetime(), refused: 0,
    connected: () => state.up,
    allowed: () => state.admin,
    lifetime: () => state.life,
    forbidden: () => { state.refused++; },
    timeoutMs: 10_000,
  };
  return state;
}

// --- Export, About ----------------------------------------------------------------------------------------------

describe('export and About', () => {
  it('says which schema an export has, what it needs, and what a file holds', () => {
    expect(SCHEMA_WORDS).toMatch(/^Exports schema 2: /);
    expect(SCHEMA_WORDS).toContain('This file needs a server that has Backup.');
    expect(BACKUP_HELP).toContain('Cameras and their states and order');
    expect(BACKUP_HELP).toContain('Viewing');
    expect(BACKUP_HELP).toContain('People, devices and notifications aren’t included.');
  });

  it('names the file by the day in the server’s time zone', () => {
    const at = Date.UTC(2026, 11, 17, 3, 0) * 1000;
    expect(exportFileName(at, 'Etc/UTC')).toBe('spywake-settings-2026-12-17.toml');
    expect(exportFileName(at, 'America/Boise')).toBe('spywake-settings-2026-12-16.toml');
  });

  it('says how long the server has run, and its version from the build line', () => {
    expect(runningFor(30_000_000)).toBe('Less than a minute');
    expect(runningFor(5 * 60_000_000)).toBe('5 minutes');
    expect(runningFor((2 * 60 + 1) * 60_000_000)).toBe('2 hours 1 minute');
    expect(runningFor((76 * 60 + 5) * 60_000_000)).toBe('3 days 4 hours');
    expect(runningFor(24 * 3_600_000_000)).toBe('1 day');
    expect(versionText('0.1.0\nweb application: embedded')).toBe('Spywake 0.1.0');
  });
});

// --- Health ---------------------------------------------------------------------------------------------------------

describe('health', () => {
  const running = { state: 'running', label: 'Running', words: 'On 2 cameras' } as const;

  it('gives each part a dot and words, and a problem a link to its page', () => {
    const rows = healthRows({ status: status(10), awayNames: [], detector: running, analysis: true });
    expect(rows.map((row) => [row.id, row.tone, row.label])).toEqual([
      ['recording', 'good', 'Running'], ['storage', 'good', 'Available'], ['detection', 'good', 'Running'], ['index', 'good', 'Ready'],
    ]);
    expect(rows.every((row) => row.link === null)).toBe(true);
  });

  it('a newer version of the model that didn’t load makes Detection amber, with its words, though it runs', () => {
    const words = 'Version 2 of fake didn’t load, so detection stays on 1. On 2 cameras';
    const rows = healthRows({ status: status(10), awayNames: [], detector: { ...running, words, warning: true }, analysis: true });
    expect(rows.find((row) => row.id === 'detection')).toMatchObject({ tone: 'slow', label: 'Running', help: words, link: { href: '/settings/detection' } });
  });

  it('a drive away is amber with its name and a link to Storage; a failed recorder is red; a check of the index is amber', () => {
    const rows = healthRows({
      status: status(10, [], { recorder: 'failed', storage: 'degraded' }, { recovery: { state: 'scanning', checked: 3 } }),
      awayNames: ['Disk Two 2TB'], detector: { state: 'behind', label: 'Behind', words: 'Porch is 2.0 s behind' }, analysis: true,
    });
    const by = new Map(rows.map((row) => [row.id, row]));
    expect(by.get('recording')).toMatchObject({ tone: 'bad', label: 'Failed' });
    expect(by.get('storage')).toMatchObject({ tone: 'slow', label: 'Partly available', help: '“Disk Two 2TB” isn’t connected', link: { href: '/settings/storage', label: 'Storage' } });
    expect(by.get('detection')).toMatchObject({ tone: 'slow', label: 'Behind', link: { href: '/settings/detection' } });
    expect(by.get('index')).toMatchObject({ tone: 'slow', label: 'Checking footage' });
  });

  it('cameras not sending pictures make Recording amber with a link to Cameras; no Detection row without analysis', () => {
    const rows = healthRows({ status: status(10, [], { ingest: 'degraded' }), awayNames: [], detector: null, analysis: false });
    expect(rows.map((row) => row.id)).toEqual(['recording', 'storage', 'index']);
    expect(rows[0]).toMatchObject({ tone: 'slow', label: 'Running', link: { href: '/settings/cameras' } });
  });

  it('before /status answers, every row says it isn’t known yet', () => {
    const rows = healthRows({ status: null, awayNames: [], detector: running, analysis: true });
    expect(rows.filter((row) => row.id !== 'detection').every((row) => row.tone === 'quiet' && row.label === 'Checking…')).toBe(true);
  });
});

// --- Restart ------------------------------------------------------------------------------------------------------

describe('a newer start', () => {
  it('is a live stream that started after the receipt’s time, with the recorder running', () => {
    const at = 5_000_000;
    expect(startedSince(status(at + 2_000_000, [health(stream('live', at + 1), stream('live', 1))]), at)).toBe(true);
    // Only streams that started before: not yet.
    expect(startedSince(status(at + 2_000_000, [health(stream('live', at - 1), stream('live', at))]), at)).toBe(false);
    // A disabled stream's time says nothing about recording.
    expect(startedSince(status(at + 2_000_000, [health(stream('disabled', at + 5), stream('live', 1))]), at)).toBe(false);
    // A stream that went offline, stalled or is still connecting after it: its state began later, but nothing started.
    for (const state of ['offline', 'stalled', 'connecting', 'refused', 'auth_failed'] as const) {
      expect(startedSince(status(at + 2_000_000, [health(stream(state, at + 1), stream('live', 1))]), at), state).toBe(false);
    }
    // Starting isn't running yet.
    expect(startedSince(status(at + 2_000_000, [health(stream('live', at + 1), stream('live', 1))], { recorder: 'starting' }), at)).toBe(false);
    // Nothing to record, or no cameras at all: there is no evidence, however late the sample.
    expect(startedSince(status(at + 9_000_000, [health(stream('disabled', 1), stream('disabled', 1))]), at)).toBe(false);
    expect(startedSince(status(at + 9_000_000, []), at)).toBe(false);
  });
});

describe('Restart', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  function rig(answers: { send?: () => Promise<Result<Status>> } = {}) {
    const context = engine();
    const states: RestartState[] = [];
    const reads: Result<Status>[] = [];
    let sent = 0;
    const keys: string[] = [];
    // This tab's own clock, in ms: only it decides how long a kept key may be replayed.
    const clock = { ms: 0 };
    const restart = new Restart({
      context,
      send: (key) => { sent++; keys.push(key); return answers.send?.() ?? Promise.resolve(ok(status(1_000))); },
      status: () => Promise.resolve(reads.shift() ?? ok(status(1_500, [health(stream('live', 1), stream('live', 1))]))),
      onchange: (state) => states.push(state),
      now: () => clock.ms,
    });
    return { restart, context, states, reads, sent: () => sent, keys, clock };
  }

  it('replays a kept key only within an hour of the first send, checked before every send', async () => {
    let answers: Result<Status>[] = [network, network];
    const { restart, states, sent, clock } = rig({ send: () => Promise.resolve(answers.shift() ?? network) });
    await restart.start();
    expect(sent()).toBe(2);
    expect(states.at(-1)).toEqual({ kind: 'unconfirmed', sent: false });
    // 61 minutes on: Check Again sends nothing, says it isn't known, and drops the key.
    clock.ms = 61 * 60_000;
    answers = [ok(status(2_500))];
    restart.checkAgain();
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(sent()).toBe(2);
    expect(states.at(-1)).toEqual({ kind: 'unknown', why: 'expired' });
    restart.checkAgain();
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(sent()).toBe(2);
  });

  it('a replay that starts inside the hour sends nothing more once it has passed', async () => {
    let answers: Result<Status>[] = [network, network];
    const { restart, states, sent, clock } = rig({ send: () => Promise.resolve(answers.shift() ?? network) });
    await restart.start();
    clock.ms = 59 * 60_000 + 55_000;
    // The replay's answer is lost after the hour has passed: the engine's repeat would be a send, so none goes.
    answers = [];
    const before = sent();
    restart.checkAgain();
    clock.ms = 60 * 60_000 + 5_000;
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(sent()).toBe(before + 1);
    expect(states.at(-1)).toEqual({ kind: 'unknown', why: 'expired' });
  });

  it('says in the row that it isn’t known, with no Check Again once the key is dropped', () => {
    expect(restartLine({ kind: 'unconfirmed', sent: false })).toMatchObject({ text: 'No answer from the server, so it isn’t known whether recording restarted.', action: { kind: 'check-again' } });
    const expired = restartLine({ kind: 'unknown', why: 'expired' });
    expect(expired?.text).toMatch(/^It isn’t known whether recording restarted/);
    expect(expired?.text).toContain('Restart…');
    expect(expired?.action).toBeUndefined();
    const refused = restartLine({ kind: 'unknown', why: 'refused' });
    expect(refused?.text).toMatch(/^It isn’t known whether recording restarted/);
    expect(refused?.text).toContain('the server couldn’t confirm the earlier request');
    expect(refused?.action).toBeUndefined();
    expect(restartLine({ kind: 'idle' })).toBeNull();
  });

  it('a refused replay keeps the doubt and drops the key', async () => {
    let answers: Result<Status>[] = [network, network];
    const { restart, states, sent, reads } = rig({ send: () => Promise.resolve(answers.shift() ?? network) });
    await restart.start();
    answers = [api(409, 'idempotency_mismatch')];
    restart.checkAgain();
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(sent()).toBe(3);
    expect(states.at(-1)).toEqual({ kind: 'unknown', why: 'refused' });
    restart.checkAgain();
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS * 5);
    expect(sent()).toBe(3);
    expect(reads).toHaveLength(0);
    // The engine's own repeat refused after a lost answer: as doubtful as a replay from Check Again.
    const again = rig({ send: () => Promise.resolve(answers.shift() ?? network) });
    answers = [network, api(409, 'idempotency_mismatch')];
    await again.restart.start();
    expect(again.states.at(-1)).toEqual({ kind: 'unknown', why: 'refused' });
  });

  it('stays Restarting… until /status shows a start newer than the request, then says it restarted', async () => {
    const { restart, states, reads } = rig();
    reads.push(ok(status(1_400, [health(stream('live', 900), stream('live', 900))])));
    reads.push(ok(status(2_400, [health(stream('live', 900), stream('live', 900))])));
    reads.push(ok(status(3_400, [health(stream('live', 3_000), stream('live', 900))])));
    await restart.start();
    expect(states.at(-1)).toEqual({ kind: 'restarting' });
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(states.at(-1)).toEqual({ kind: 'restarting' });
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(states.at(-1)).toEqual({ kind: 'restarted', atUs: 3_400 });
    // Nothing more is read once it has started.
    const after = states.length;
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS * 5);
    expect(states.length).toBe(after);
  });

  it('says so plainly when no newer start comes, and Check Again watches again', async () => {
    const { restart, states, reads } = rig();
    await restart.start();
    await vi.advanceTimersByTimeAsync(RESTART_WAIT_MS + RESTART_POLL_MS);
    expect(states.at(-1)).toEqual({ kind: 'unconfirmed', sent: true });
    reads.push(ok(status(40_000_000, [health(stream('live', 39_000_000), stream('live', 1))])));
    restart.checkAgain();
    expect(states.at(-1)).toEqual({ kind: 'restarting' });
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(states.at(-1)).toEqual({ kind: 'restarted', atUs: 40_000_000 });
  });

  it('Restarting… from the moment it is confirmed, before the server answers', async () => {
    let answer: (result: Result<Status>) => void = () => {};
    const { restart, states, sent } = rig({ send: () => new Promise((done) => { answer = done; }) });
    const starting = restart.start();
    expect(states).toEqual([{ kind: 'restarting' }]);
    expect(sent()).toBe(1);
    answer(ok(status(1_000)));
    await starting;
    expect(states.at(-1)).toEqual({ kind: 'restarting' });
  });

  it('an unanswered request is sent again once with the same key; still unanswered, it claims nothing and reads nothing', async () => {
    let answers: Result<Status>[] = [network, network];
    const { restart, states, reads, sent, keys } = rig({ send: () => Promise.resolve(answers.shift() ?? network) });
    reads.push(ok(status(4_000, [health(stream('live', 3_000), stream('live', 3_000))])));
    await restart.start();
    expect(sent()).toBe(2);
    expect(new Set(keys).size).toBe(1);
    expect(states.at(-1)).toEqual({ kind: 'unconfirmed', sent: false });
    await vi.advanceTimersByTimeAsync(RESTART_WAIT_MS * 2);
    expect(states.at(-1)).toEqual({ kind: 'unconfirmed', sent: false });
    // Nothing was read: without the receipt's time no sample could be evidence.
    expect(reads).toHaveLength(1);
    // Check Again asks about the same action, with its key: the server's receipt gives the time to measure from.
    answers = [ok(status(2_500))];
    restart.checkAgain();
    expect(states.at(-1)).toEqual({ kind: 'restarting' });
    await vi.advanceTimersByTimeAsync(RESTART_POLL_MS);
    expect(sent()).toBe(3);
    expect(new Set(keys).size).toBe(1);
    expect(states.at(-1)).toEqual({ kind: 'restarted', atUs: 4_000 });
  });

  it('with nothing to record there is no evidence: it stays unconfirmed, with Check Again', async () => {
    const { restart, states, reads } = rig();
    for (let i = 0; i < 40; i++) reads.push(ok(status(2_000 + i * 1_000_000, [health(stream('disabled', 1), stream('disabled', 1))])));
    await restart.start();
    await vi.advanceTimersByTimeAsync(RESTART_WAIT_MS + RESTART_POLL_MS);
    expect(states.at(-1)).toEqual({ kind: 'unconfirmed', sent: true });
    expect(states.some((state) => state.kind === 'restarted')).toBe(false);
  });

  it('a refusal says the server’s words and watches nothing; nothing is sent while the server isn’t answering', async () => {
    const refused = rig({ send: () => Promise.resolve(api(409, 'conflict')) });
    await refused.restart.start();
    expect(refused.states.at(-1)).toEqual({ kind: 'refused', text: 'The server didn’t restart recording: Server says conflict.' });
    const offline = rig();
    offline.context.up = false;
    await offline.restart.start();
    expect(offline.sent()).toBe(0);
    expect(offline.states.at(-1)).toEqual({ kind: 'offline' });
  });

  it('stops watching when its page goes', async () => {
    const { restart, context, states } = rig();
    await restart.start();
    const count = states.length;
    context.life.end();
    await vi.advanceTimersByTimeAsync(RESTART_WAIT_MS * 2);
    expect(states.length).toBe(count);
  });
});

describe('set on the server’s computer', () => {
  const settings = { data_directory: '/srv/sw/data', listen: '127.0.0.1:9443', origin: 'https://127.0.0.1:9443', segment_us: 60_000_000, quota_bytes: null, quota_location_id: null };
  it('lists the listen address, origin, data folder, segment length and footage cap, each with its command', () => {
    const rows = macRows(settings, []);
    expect(rows.map((row) => row.id)).toEqual(['listen', 'origin', 'data-folder', 'segment-length', 'footage-cap']);
    expect(rows.map((row) => row.value)).toEqual(['127.0.0.1:9443', 'https://127.0.0.1:9443', '/srv/sw/data', '60 s', 'No limit']);
    expect(rows.map((row) => row.command)).toEqual([
      'spywake run --listen <address:port>', 'spywake run --origin <https://name:port>', 'spywake --data-dir <folder> run',
      'spywake config export server.toml', 'spywake storage quota <size>',
    ]);
    for (const id of ['listen', 'origin', 'data-folder', 'segment-length']) expect(rows.find((row) => row.id === id)?.help).toContain('Takes effect when the server starts.');
  });
  it('shows the commands alone before the server answers', () => {
    expect(macRows(null, []).every((row) => row.value === null)).toBe(true);
  });
});

// --- Import -------------------------------------------------------------------------------------------------------

describe('the import preview in words', () => {
  const names = { cameraName: (id: string) => ({ 'cam-1': 'Carport', 'cam-2': 'Barn', 'cam-3': 'Side gate' } as Record<string, string>)[id] ?? id, cameraCount: 10 };

  it('says what changes for cameras, presets and Viewing, and what stays', () => {
    const summary = importSummary(preview({
      changes: {
        ...preview().changes,
        cameras: [
          { id: 'cam-1', name: 'Carport', change: 'changed', parts: ['recording', 'retention'] },
          { id: 'cam-2', name: 'Barn', change: 'changed', parts: ['recording', 'retention'] },
          { id: 'cam-9', name: 'Garage', change: 'added', parts: [] },
        ],
        zones: [
          { id: 'z1', name: 'Path', change: 'added', parts: [], camera_id: 'cam-3' },
          { id: 'z2', name: 'Gate', change: 'changed', parts: ['polygon'], camera_id: 'cam-3' },
        ],
        presets: [
          { id: 'p1', name: 'Night only', change: 'added', parts: [] },
          { id: 'p2', name: '4K around events', change: 'changed', parts: ['recording'] },
        ],
        kept: ['viewing', 'camera_order', 'notifications', 'people'],
      },
    }), names);
    expect(summary.changes).toEqual([
      { id: 'cameras', title: 'Cameras', text: 'Adds “Garage”. Carport and Barn: recording and retention. Side gate: two zones. The other 7 stay as they are.' },
      { id: 'presets', title: 'Presets', text: 'Adds “Night only”. Changes “4K around events”.' },
      { id: 'viewing', title: 'Viewing and camera order', text: 'Not in this file, so they stay as they are.' },
    ]);
    expect(summary.blocked).toBe(false);
  });

  it('a blocked file never says it matches the server, even with nothing else to change', () => {
    const blocked = importSummary(preview({ blockers: [{ code: 'use_remove_action', kind: 'camera', id: 'cam-2', name: 'Barn', message: 'm' }] }), names);
    expect(blocked.changes).toEqual([]);
    expect(blocked.blocked).toBe(true);
    // An older file that leaves viewing out keeps it: still no changes, so no What changes section.
    const blocker = { code: 'use_remove_action', kind: 'camera', id: 'cam-2', name: 'Barn', message: 'm' } as const;
    const older = importSummary(preview({ blockers: [blocker], changes: { ...preview().changes, kept: ['viewing', 'camera_order'] } }), names);
    expect(older.changes).toEqual([]);
    expect(older.blocked).toBe(true);
  });

  it('a file that changes nothing says so', () => {
    expect(importSummary(preview(), names).changes).toEqual([{ id: 'nothing', title: 'Nothing changes', text: 'This file has the server’s settings as they are now.' }]);
    // It matches the server's settings now: after an unanswered import, the sheet offers Done.
    expect(importSummary(preview(), names).matches).toBe(true);
    expect(importSummary(preview({ blockers: [{ code: 'use_remove_action', kind: 'camera', id: 'cam-2', name: 'Barn', message: 'm' }] }), names).matches).toBe(false);
    expect(importSummary(preview({ changes: { ...preview().changes, viewing: true } }), names).matches).toBe(false);
  });

  it('lists blockers in the server’s fixed words, which block Replace Settings', () => {
    const summary = importSummary(preview({
      blockers: [
        { code: 'use_remove_action', kind: 'camera', id: 'cam-2', name: 'Barn', message: 'The file leaves out a camera this server has; remove it from the server first.' },
        { code: 'retired_id', kind: 'preset', id: 'p9', name: 'Old', message: 'This ID was removed from this server and can’t be used again.' },
      ],
    }), names);
    expect(summary.blocked).toBe(true);
    expect(summary.blockers).toEqual([
      '“Barn”: The file leaves out a camera this server has; remove it from the server first.',
      '“Old”: This ID was removed from this server and can’t be used again.',
    ]);
  });

  it('says what each warning means, with a location’s name for its folder check', () => {
    const summary = importSummary(preview({
      warnings: [
        { code: 'ignored_field', field: 'analysis.preview_max_bytes', message: 'x' },
        { code: 'ignored_field', field: 'cameras.c1.analysis.preview_every_us', message: 'x' },
        { code: 'checked_when_imported', field: 'storage.loc-1.directory', message: 'x' },
      ],
      changes: { ...preview().changes, locations: [{ id: 'loc-1', name: 'Archive', change: 'added', parts: [] }] },
    }), names);
    expect(summary.warnings).toEqual([
      'This file has stills settings this server doesn’t use yet. They’re left out.',
      '“Archive”’s folder is checked when the file is imported: its drive has to be connected then.',
    ]);
  });

  it('lists each login whose password is asked for afterwards, with the cameras that wait for it', () => {
    const summary = importSummary(preview({
      passwords: [
        { credential_id: 'l1', name: 'Barn login', username: 'admin', new: true, camera_ids: ['cam-2'] },
        { credential_id: 'l2', name: 'Shared', username: 'viewer', new: false, camera_ids: ['cam-1', 'cam-3'] },
      ],
    }), names);
    expect(summary.passwords).toEqual([
      { id: 'l1', title: 'Barn login', text: 'New on this server. Barn can’t connect until its password is entered. You’re asked for it once the import is done.' },
      { id: 'l2', title: 'Shared', text: 'This server has it without a password. Carport and Side gate can’t connect until it’s entered. You’re asked for it once the import is done.' },
    ]);
  });

  it('names a camera the file adds from the file, as the server isn’t showing it yet', () => {
    const summary = importSummary(preview({
      changes: { ...preview().changes, cameras: [{ id: 'cam-9', name: 'Garage', change: 'added', parts: [] }] },
      passwords: [{ credential_id: 'l9', name: 'Garage login', username: 'admin', new: true, camera_ids: ['cam-9'] }],
    }), names);
    expect(summary.passwords[0].text).toBe('New on this server. Garage can’t connect until its password is entered. You’re asked for it once the import is done.');
  });

  it('keeps the retention estimate for the sheet, and says when there isn’t one', () => {
    const estimate = { at_us: 1, incomplete: [], cameras: [{ camera_id: 'cam-1', events: 96, streams: [{ stream: 'main' as const, recorded_us: 380 * 3_600_000_000, bytes: 1, first_us: null, last_us: null }] }] };
    expect(importSummary(preview({ retention: estimate }), names).retention).toEqual({ kind: 'estimate', estimate });
    expect(importSummary(preview(), names).retention).toEqual({ kind: 'unknown' });
    expect(importSummary(preview({ retention: { at_us: 1, incomplete: [], cameras: [] } }), names).retention).toEqual({ kind: 'none' });
  });
});

describe('importing a settings file', () => {
  const file = 'schema_version = 2\n';
  function client(script: { previews?: Result<ImportPreview>[]; puts?: Result<string>[]; versions?: string[] } = {}) {
    const calls: { kind: string; match?: string; key?: string; body?: string }[] = [];
    const versions = [...(script.versions ?? ['"7"'])];
    const backup: BackupClient = {
      configuration: async () => {
        calls.push({ kind: 'version' });
        return ok('schema_version = 2', { ETag: versions.length > 1 ? versions.shift()! : versions[0] });
      },
      importPreview: async (body, match, key) => {
        calls.push({ kind: 'preview', match, key, body });
        return script.previews?.shift() ?? ok(preview());
      },
      putConfiguration: async (body, match) => {
        calls.push({ kind: 'put', match, body });
        return script.puts?.shift() ?? ok('');
      },
    };
    return { backup, calls };
  }

  it('previews the file against the version the person is looking at, and a blocker makes it unimportable', async () => {
    const blocked = preview({ blockers: [{ code: 'use_remove_action', kind: 'camera', id: 'c', name: 'Barn', message: 'm' }] });
    const { backup, calls } = client({ previews: [ok(blocked)] });
    const checked = await checkFile(backup, engine(), file);
    expect(checked).toEqual({ kind: 'preview', preview: blocked, match: '"7"', again: false });
    expect(calls.map((call) => call.kind)).toEqual(['version', 'preview']);
    expect(calls[1]).toMatchObject({ match: '"7"', body: file });
  });

  it('a preview’s own 412 reads the version again and previews once more', async () => {
    const { backup, calls } = client({ previews: [api(412, 'stale_version', { current_version: 8 }), ok(preview())], versions: ['"7"', '"8"'] });
    const checked = await checkFile(backup, engine(), file);
    expect(checked).toMatchObject({ kind: 'preview', match: '"8"' });
    expect(calls.map((call) => call.kind)).toEqual(['version', 'preview', 'version', 'preview']);
    expect(calls[1].key).not.toBe(calls[3].key);
  });

  it('a preview waits as long as a retention estimate can take: one answered after 40 s is shown', async () => {
    vi.useFakeTimers();
    try {
      const slow = preview({ changes: { ...preview().changes, viewing: true } });
      const { backup: base, calls } = client();
      const backup: BackupClient = { ...base, importPreview: (body, match, key) => {
        calls.push({ kind: 'preview', match, key, body });
        return new Promise((done) => setTimeout(() => done(ok(slow)), 40_000));
      } };
      const checking = checkFile(backup, engine(), file);
      await vi.advanceTimersByTimeAsync(41_000);
      expect(await checking).toMatchObject({ kind: 'preview', preview: slow });
      expect(calls.map((call) => call.kind)).toEqual(['version', 'preview']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a preview with no answer at all is asked once more with the same key, each waiting 90 s', async () => {
    vi.useFakeTimers();
    try {
      const { backup: base, calls } = client();
      const backup: BackupClient = { ...base, importPreview: (body, match, key) => {
        calls.push({ kind: 'preview', match, key, body });
        return new Promise(() => {});
      } };
      const checking = checkFile(backup, engine(), file);
      await vi.advanceTimersByTimeAsync(89_000);
      expect(calls.filter((call) => call.kind === 'preview')).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(92_000);
      expect(await checking).toEqual({ kind: 'unanswered' });
      const keys = calls.filter((call) => call.kind === 'preview').map((call) => call.key);
      expect(keys).toHaveLength(2);
      expect(new Set(keys).size).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a file the server can’t read says so in fixed words; one too large isn’t sent', async () => {
    const { backup } = client({ previews: [api(400, 'malformed')] });
    expect(await checkFile(backup, engine(), file)).toEqual({ kind: 'unreadable', text: 'This isn’t a settings file this server can read.' });
    const big = client();
    expect(await checkFile(big.backup, engine(), 'x'.repeat(IMPORT_MAX_BYTES + 1))).toEqual({ kind: 'unreadable', text: 'This file is larger than a settings file can be (2 MB).' });
    expect(big.calls).toEqual([]);
  });

  it('Replace Settings commits with the same version; a 412 makes a fresh preview to ask again', async () => {
    const fresh = preview({ changes: { ...preview().changes, viewing: true } });
    const { backup, calls } = client({ puts: [api(412, 'stale_version', { current_version: 9 }), ok('')], previews: [ok(fresh)], versions: ['"9"'] });
    const stale = await commitFile(backup, engine(), file, '"7"');
    expect(stale).toEqual({ kind: 'stale', next: { kind: 'preview', preview: fresh, match: '"9"', again: true } });
    expect(calls.map((call) => [call.kind, call.match])).toEqual([['put', '"7"'], ['version', undefined], ['preview', '"9"']]);
    expect(await commitFile(backup, engine(), file, '"9"')).toEqual({ kind: 'imported' });
  });

  it('a refusal says the server’s reason in words', async () => {
    const refused = client({ puts: [api(409, 'use_remove_action')] });
    expect(await commitFile(refused.backup, engine(), file, '"7"')).toMatchObject({ kind: 'refused' });
  });

  it('no answer settles nothing: an unmoved version can’t say the import didn’t happen, so nothing is read', async () => {
    const same = client({ puts: [network], versions: ['"7"'] });
    expect(await commitFile(same.backup, engine(), file, '"7"')).toEqual({ kind: 'unclear' });
    expect(same.calls.map((call) => call.kind)).toEqual(['put']);
  });

  it('sends nothing while the server isn’t answering, and nothing once the page has gone', async () => {
    const { backup, calls } = client();
    const offline = engine();
    offline.up = false;
    expect(await checkFile(backup, offline, file)).toEqual({ kind: 'offline' });
    expect(await commitFile(backup, offline, file, '"7"')).toEqual({ kind: 'offline' });
    const gone = engine();
    gone.life.end();
    expect(await commitFile(backup, gone, file, '"7"')).toEqual({ kind: 'stopped' });
    expect(calls).toEqual([]);
  });

  it('a 403 asks the session to check access', async () => {
    const { backup } = client({ previews: [api(403, 'forbidden')] });
    const context = engine();
    expect(await checkFile(backup, context, file)).toEqual({ kind: 'forbidden' });
    expect(context.refused).toBe(1);
  });
});

// --- This device and Account -------------------------------------------------------------------------------------

describe('a viewer’s cameras', () => {
  it('are the grants joined to the catalog, in the catalog’s order: a grant for a camera that’s gone is left out', () => {
    const catalog = [{ id: 'b', name: 'Barn' }, { id: 'a', name: 'Porch' }, { id: 'c', name: 'Gate' }];
    const grants = [
      { camera_id: 'a', live: true, playback: false },
      { camera_id: 'gone', live: true, playback: true },
      { camera_id: 'b', live: true, playback: true, sound: true },
    ];
    expect(grantedCameras(grants, catalog)).toEqual([
      { id: 'b', name: 'Barn', live: true, playback: true, sound: true, talk: false },
      { id: 'a', name: 'Porch', live: true, playback: false, sound: false, talk: false },
    ]);
    expect(grantedCameras(grants, null)).toEqual([]);
  });
});

describe('the grid layout’s summary', () => {
  const names = new Map([['a', 'North yard'], ['b', 'Front porch'], ['c', 'Side gate']]);
  it('says Fit All, or the columns, each larger tile and how many are framed', () => {
    expect(gridSummary(null, names)).toBe('Fit All, in the camera order. Set with Arrange on the grid.');
    expect(gridSummary({ v: 1, cols: 3, order: ['a', 'b', 'c'], spans: { a: [2, 2], b: [1, 2] }, frames: { a: [0.2, 0.5], c: [0.5, 0.1] } }, names))
      .toBe('3 columns · North yard 2×2, Front porch 1×2 · 2 tiles framed. Set with Arrange on the grid.');
    expect(gridSummary({ v: 1, cols: 1, order: ['a'], spans: {}, frames: { a: [0, 0] } }, names)).toBe('1 column · 1 tile framed. Set with Arrange on the grid.');
    // A camera that's gone from the catalog isn't named.
    expect(gridSummary({ v: 1, cols: 2, order: ['x'], spans: { x: [2, 1] }, frames: {} }, names)).toBe('2 columns. Set with Arrange on the grid.');
  });
});

describe('the live picture’s words', () => {
  it('give this page’s last measured hold, or about 0.2 s before one is measured', () => {
    expect(holdHelp(null)).toContain(', about 0.2 s.');
    expect(holdHelp(250_000)).toContain(', now 0.25 s.');
    expect(holdHelp(900_000)).toContain(', now 0.4 s.');
  });
  it('keeps the last measured hold a camera view used in this tab: capped by what it can buffer, and none for an estimate', () => {
    expect(get(measuredHold)).toBeNull();
    noteHold(0, 400_000, true);
    noteHold(300_000, 400_000, false);
    expect(get(measuredHold)).toBeNull();
    noteHold(180_000, 400_000, true);
    noteHold(0, 400_000, true);
    expect(get(measuredHold)).toBe(180_000);
    noteHold(350_000, 120_000, true);
    expect(get(measuredHold)).toBe(120_000);
  });
  it('shows a measured zero as one, keeping the estimate for a view that hasn’t measured yet', () => {
    noteHold(350_000, 0, true);
    expect(get(measuredHold)).toBe(0);
    expect(holdHelp(get(measuredHold))).toContain(', now 0 s.');
    expect(holdHelp(0)).not.toContain('about 0.2 s');
  });
});

// Types the tests lean on, so a change to the API's fixtures shows here first.
const _info: Pick<Info, 'build' | 'timezone'> = { build: 'x', timezone: 'Etc/UTC' };
void _info;
