// Settings → Server in words: what a settings file
// holds, About (version, running for), Health (recording, storage, detection and the index,
// each with a dot and words, a problem linking to its page), what is set on the server's computer, and whether `/status` shows recording started again after
// a restart (4.6: Restart stays "Restarting…" until then). Plain TypeScript, tested without a browser.
import type { NameHealth, RemoteAccess, RemoteAccessTestResult, ServerSettings, Status } from '../../lib/sw/api';
import type { DetectorNow } from './detection';
import type { RowLine } from './lines';
import { onMacRows, type Location, type OnMacRow } from './storage';
import { namesText } from '../words';

// --- Backup -------------------------------------------------------------------------------------------------------

/** The schema the settings file is exported as: each camera's state, the camera order and Viewing. */
export const EXPORT_SCHEMA = 2;
export const SCHEMA_WORDS = 'Exports schema 2: with each camera’s state, the camera order, Viewing and Backup. This file needs a server that has Backup.';
/** What a settings file includes and leaves out. */
export const BACKUP_HELP = 'Cameras and their states and order, presets, storage, detection, zones, masks, Viewing, Backup and camera logins without their passwords. '
  + 'People, devices and notifications aren’t included.';

/** The exported file's name: the day it was made, in the server's time zone. */
export function exportFileName(atUs: number, timeZone: string): string {
  const parts = new Intl.DateTimeFormat('en-CA', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit' }).format(new Date(atUs / 1000));
  return `spywake-settings-${parts}.toml`;
}

// --- About --------------------------------------------------------------------------------------------------------

/** "Spywake 0.2.0": the build's first line, which is its version. */
export function versionText(build: string): string {
  const version = build.split(/\r?\n/)[0]?.trim();
  return version ? `Spywake ${version}` : 'Spywake';
}

const unit = (count: number, one: string) => `${count} ${one}${count === 1 ? '' : 's'}`;

/** How long the server has been running, to the two largest units: "3 days 4 hours", "5 minutes". */
export function runningFor(uptimeUs: number): string {
  const minutes = Math.floor(uptimeUs / 60_000_000);
  if (minutes < 1) return 'Less than a minute';
  const days = Math.floor(minutes / 1_440);
  const hours = Math.floor((minutes % 1_440) / 60);
  const mins = minutes % 60;
  if (days) return hours ? `${unit(days, 'day')} ${unit(hours, 'hour')}` : unit(days, 'day');
  if (hours) return mins ? `${unit(hours, 'hour')} ${unit(mins, 'minute')}` : unit(hours, 'hour');
  return unit(mins, 'minute');
}

/** The server's time zone, as the row explains it. */
export const TIME_ZONE_HELP = 'The server’s time zone. Every time in Spywake is shown in it.';

/** What the time format changes, and what it doesn't. */
export const TIME_FORMAT_HELP = 'How every time of day is written, on every device and in emails. Text drawn on a camera’s picture has its own format.';

// --- Health -------------------------------------------------------------------------------------------------------

/** One Health row: its dot (good green, slow amber, bad red, quiet none), its words, and a link where there's a problem. */
type HealthRow = {
  readonly id: 'recording' | 'storage' | 'detection' | 'index' | 'name' | 'outside-access';
  readonly title: string;
  readonly tone: 'good' | 'slow' | 'bad' | 'quiet';
  readonly label: string;
  readonly help: string | null;
  readonly link: { readonly href: string; readonly label: string } | null;
};

const CHECKING = 'Checking…';
const NAME_HEALTH: Record<NameHealth, Pick<HealthRow, 'tone' | 'label' | 'help'>> = {
  setting_up: { tone: 'slow', label: 'Setting up', help: 'Waiting for the DNS record or certificate.' },
  working: { tone: 'good', label: 'Working', help: null },
  renewing_certificate: { tone: 'slow', label: 'Renewing certificate', help: 'The current certificate still works.' },
  name_service_unreachable: { tone: 'slow', label: 'Retrying', help: 'The server could not publish its address.' },
  retrying_registration: { tone: 'slow', label: 'Retrying', help: 'The server could not register the name.' },
  retrying_certificate: { tone: 'slow', label: 'Retrying', help: 'The server could not obtain its certificate.' },
  certificate_expired: { tone: 'bad', label: 'Certificate expired', help: 'The server will retry renewal.' },
};

/**
 * The Health group from the server's last `/status` sample, the names of footage locations that aren't
 * connected, and Detection's Now (null without analysis or before it is known). Before `/status` answers, every
 * row says it is being checked.
 */
export function healthRows(input: {
  readonly status: Status | null;
  readonly awayNames: readonly string[];
  readonly detector: DetectorNow | null;
  readonly analysis: boolean;
  readonly remote?: RemoteAccess | null;
}): HealthRow[] {
  const { status } = input;
  const component = (name: string) => status?.components?.[name];
  const rows: HealthRow[] = [];

  // Recording: the recorder's tasks, and whether every camera sends pictures.
  const recorder = component('recorder');
  if (!status) rows.push({ id: 'recording', title: 'Recording', tone: 'quiet', label: CHECKING, help: null, link: null });
  else if (recorder === 'running' && component('ingest') === 'degraded') {
    rows.push({ id: 'recording', title: 'Recording', tone: 'slow', label: 'Running', help: 'Some cameras aren’t sending pictures.', link: { href: '/settings/cameras', label: 'Cameras' } });
  } else {
    const words: Record<string, Pick<HealthRow, 'tone' | 'label'>> = {
      running: { tone: 'good', label: 'Running' },
      starting: { tone: 'quiet', label: 'Starting' },
      stopping: { tone: 'quiet', label: 'Stopping' },
      stopped: { tone: 'bad', label: 'Stopped' },
      failed: { tone: 'bad', label: 'Failed' },
    };
    const said = words[recorder ?? ''] ?? { tone: 'quiet', label: 'Not known' };
    rows.push({ id: 'recording', title: 'Recording', ...said, help: said.tone === 'bad' ? 'No camera is recording.' : null, link: null });
  }

  // Storage: every location there, partly available while one is away, failed when the server says so.
  const storage = component('storage');
  if (!status) rows.push({ id: 'storage', title: 'Storage', tone: 'quiet', label: CHECKING, help: null, link: null });
  else if (storage === 'failed') {
    rows.push({ id: 'storage', title: 'Storage', tone: 'bad', label: 'Failed', help: 'Recording has stopped.', link: { href: '/settings/storage', label: 'Storage' } });
  } else if (storage === 'degraded' || input.awayNames.length) {
    const quoted = input.awayNames.map((name) => `“${name}”`);
    const help = quoted.length ? `${namesText(quoted)} ${quoted.length === 1 ? 'isn’t' : 'aren’t'} connected` : 'A location isn’t available';
    rows.push({ id: 'storage', title: 'Storage', tone: 'slow', label: 'Partly available', help, link: { href: '/settings/storage', label: 'Storage' } });
  } else {
    rows.push({ id: 'storage', title: 'Storage', tone: 'good', label: 'Available', help: null, link: null });
  }

  // Detection: Now's state, as Detection shows it.
  if (input.analysis) {
    const now = input.detector;
    if (!now) rows.push({ id: 'detection', title: 'Detection', tone: 'quiet', label: CHECKING, help: null, link: null });
    else {
      const tone: HealthRow['tone'] = now.state === 'unavailable' ? 'bad' : now.warning || now.state === 'behind' || now.state === 'slowed' ? 'slow' : now.state === 'running' ? 'good' : 'quiet';
      const problem = tone === 'slow' || tone === 'bad';
      rows.push({ id: 'detection', title: 'Detection', tone, label: now.label, help: problem ? now.words : null, link: problem ? { href: '/settings/detection', label: 'Detection' } : null });
    }
  }

  // The index: ready, or checking footage after a start that wasn't clean.
  if (!status) rows.push({ id: 'index', title: 'Index', tone: 'quiet', label: CHECKING, help: null, link: null });
  else if (status.recovery?.state === 'scanning') {
    const checked = status.recovery.checked;
    rows.push({ id: 'index', title: 'Index', tone: 'slow', label: 'Checking footage', help: checked ? `${checked.toLocaleString('en-GB')} files checked so far. Footage plays as each is checked.` : 'Footage plays as each file is checked.', link: null });
  } else if (component('index') === 'ready') {
    rows.push({ id: 'index', title: 'Index', tone: 'good', label: 'Ready', help: null, link: null });
  } else {
    rows.push({ id: 'index', title: 'Index', tone: 'bad', label: 'Not available', help: null, link: { href: '/settings/storage', label: 'Storage' } });
  }
  if (input.remote?.enabled && input.remote.name_health) {
    rows.push({ id: 'name', title: 'Name', link: null, ...NAME_HEALTH[input.remote.name_health] });
  }

  const outside = input.remote?.outside;
  if (outside?.enabled) {
    const port = outside.mapped_port ?? outside.external_port;
    const check = outside.last_test?.result;
    const row = { id: 'outside-access', title: 'Outside access', link: null } as const;
    if (check === 'ok') {
      rows.push({ ...row, tone: 'good', label: 'Working', help: null });
    } else if (check === 'refused' || check === 'timed_out') {
      rows.push({ ...row, tone: 'slow', label: "Couldn't verify from home", help: outsideTestLine(check, port).text });
    } else if (check === 'certificate' && input.remote?.expires_us == null &&
      (input.remote?.certificate === 'pending' || input.remote?.certificate === 'failed')) {
      rows.push({ ...row, tone: 'slow', label: 'Setting up', help: outsideTestLine(check, port).text });
    } else if (check) {
      rows.push({ ...row, tone: 'bad', label: 'Not reachable', help: outsideTestLine(check, port).text });
    } else if (outside.mapping === 'manual') {
      rows.push({ ...row, tone: 'slow', label: 'Forward the port on your router', help: outside.forward_to
        ? `Forward external TCP port ${port} to ${outside.forward_to} on the server’s computer.` : null });
    } else {
      rows.push({ ...row, tone: 'slow', label: 'Setting up', help: outside.public_address
        ? 'Waiting for the connection test.' : 'Waiting for the public address to be published.' });
    }
  }
  return rows;
}

// --- Restart ------------------------------------------------------------------------------------------------------

/**
 * Whether `/status` shows recording started again after `sinceUs`, the server's time on the restart's receipt:
 * the recorder running, and a stream that isn't disabled, is live, and became live after it (a restart connects every
 * camera's video again, so each stream's state begins anew). A stream that went offline or stalled later started
 * nothing, and with no stream to record there is no evidence at all.
 */
export function startedSince(status: Status, sinceUs: number): boolean {
  if (status.components?.recorder !== 'running') return false;
  return status.cameras.flatMap((camera) => [camera.value.streams.main, camera.value.streams.sub])
    .some((stream) => stream?.state === 'live' && stream.since_us > sinceUs);
}

// --- Set on the server's computer --------------------------------------------------------------------------------------

/** A row of Set on the server's computer: its help with commands between backticks, what Copy Command copies, and its value. */
type MacRow = {
  readonly id: 'listen' | 'origin' | 'data-folder' | OnMacRow['id'];
  readonly title: string;
  readonly help: string;
  readonly command: string;
  /** Only with `server.settings` once read; null hides it. */
  readonly value: string | null;
  /** An address or a path, shown in the fixed-width face. */
  readonly mono: boolean;
};

const STARTS = 'Takes effect when the server starts.';

/**
 * The rows of Set on the server's computer on the Server page: the listen address, the origin and the data folder, then
 * the segment length and the footage cap as Storage has them. Their values only with `server.settings` and its answer.
 */
export function macRows(shown: ServerSettings | null, locations: readonly Location[]): MacRow[] {
  const storage = onMacRows(shown, locations);
  const segment = storage.find((row) => row.id === 'segment-length')!;
  const cap = storage.find((row) => row.id === 'footage-cap')!;
  return [
    { id: 'listen', title: 'Listening on', help: `The address and port the server answers on. \`spywake run --listen\`. ${STARTS}`, command: 'spywake run --listen <address:port>', value: shown?.listen ?? null, mono: true },
    { id: 'origin', title: 'Origin', help: `The HTTPS address devices use to reach the server. \`spywake run --origin\`. ${STARTS}`, command: 'spywake run --origin <https://name:port>', value: shown?.origin ?? null, mono: true },
    { id: 'data-folder', title: 'Data folder', help: `Where the server keeps its settings and the index. \`spywake --data-dir\`, given each time it starts. ${STARTS}`, command: 'spywake --data-dir <folder> run', value: shown?.data_directory ?? null, mono: true },
    { ...segment, mono: false },
    { ...cap, mono: false },
  ];
}

// --- Remote access ------------------------------------------------------------------------------------------------

/** Explain what the server's connection to its public address found. */
export function outsideTestLine(result: RemoteAccessTestResult, port: number): RowLine {
  switch (result) {
    case 'ok':
      return { tone: 'info', text: 'Works. This server answered on its public address.' };
    case 'refused':
    case 'timed_out':
      return { tone: 'bad', text: `Couldn't connect. Check the router forwards port ${port} to the server's computer. Some routers don't let devices at home use the public address; if so, try your phone with Wi-Fi off.` };
    case 'certificate':
      return { tone: 'bad', text: "The certificate for this address isn't ready yet. Try again in a few minutes." };
    case 'other_server':
      return { tone: 'bad', text: 'Something else answered on this address and port.' };
  }
}
