// Save clip and snapshot on the camera screen ("Save and snapshot"), as plain functions and one
// small flow with its requests passed in, so every rule and every sentence is tested without a browser: the clip's
// range around the playhead, the export request (`GET /cameras/{id}/export`, api.md), whether a length fits the
// server's limits, what `X-Gaps` left out, the file names, and the words for each answer the server can give.
//
// A clip is downloaded by the browser itself (a link with a file name), so a clip of any size goes straight to disk
// and never through the page's memory. Before it, a HEAD of the same request (every GET path serves HEAD, api.md
// "Methods") gives the answer and the headers GET would give, without the clip: the refusals are said in words, and
// `X-Gaps` and the exported interval are known before the download starts.
import type { ExportQuery, Range, ServerLimits } from '../lib/sw/api';
import type { EventTarget } from './camera-event-route';
import { WITHOUT_SOUND } from './recorded-sound';
import { isPlainMotion, type TimelineEvent } from './timeline/events';
import { formatDayLabel, formatTime, zonedParts } from './timeline/timezone';
import { MIN_US, SEC_US } from './timeline/units';

/** The clip lengths the Save clip menu offers, around the playhead. */
export const CLIP_LENGTHS = [
  { label: '30 s', us: 30 * SEC_US },
  { label: '2 min', us: 2 * MIN_US },
  { label: '10 min', us: 10 * MIN_US },
] as const;

/**
 * A clip of `lengthUs` around `atUs`: centred on it, moved earlier so it does not run past now, then later so it does
 * not start before the main stream's oldest footage (when known; a clip is of the main stream, and the sub stream may
 * keep older footage), and cut at now if both cannot hold.
 */
export function clipRange(atUs: number, lengthUs: number, nowUs: number, oldest: { readonly mainUs: number | null }): Range {
  const earliestUs = oldest.mainUs;
  const now = Math.round(nowUs);
  let start = Math.round(atUs - lengthUs / 2);
  let end = start + lengthUs;
  if (end > now) {
    end = now;
    start = end - lengthUs;
  }
  if (earliestUs !== null && start < earliestUs) {
    start = Math.round(earliestUs);
    end = Math.min(now, start + lengthUs);
  }
  return { start_us: start, end_us: Math.max(end, start + 1) };
}

/** What the server says it can do for exports: `export.skip_gaps` and its limits (from `/info`). */
export type ExportAbility = {
  readonly skipGaps: boolean;
  readonly limits: Pick<ServerLimits, 'export_max_duration_us' | 'export_max_bytes' | 'export_max_gaps' | 'playback_max_duration_us'>;
};

/**
 * Whether a clip this long can be asked for: a plain export may span at most `export_max_duration_us`; one that skips
 * gaps may span at most `playback_max_duration_us`, and counts only its pictures against the duration. The byte limit
 * and the pictures in a span cannot be known before asking; the server says so with 413.
 */
export function clipFits(lengthUs: number, ability: ExportAbility): boolean {
  const { export_max_duration_us: maxDuration, playback_max_duration_us: maxSpan } = ability.limits;
  return lengthUs <= (ability.skipGaps ? maxSpan : maxDuration);
}

/** The export request: the main stream (the whole picture), the range, `gaps=skip` only when advertised, and `sound=1` when its sound is wanted. */
export function exportQuery(range: Range, ability: ExportAbility, sound = false): ExportQuery {
  const query: ExportQuery = { stream: 'main', start_us: range.start_us, end_us: range.end_us };
  if (ability.skipGaps) query.gaps = 'skip';
  if (sound) query.sound = 1;
  return query;
}

/** The export's path under the server's origin, for the HEAD and the download. */
export function exportPath(cameraId: string, query: ExportQuery): string {
  const search = new URLSearchParams({ stream: query.stream, start_us: String(query.start_us), end_us: String(query.end_us) });
  if (query.gaps) search.set('gaps', query.gaps);
  if (query.sound) search.set('sound', String(query.sound));
  return `/v0/cameras/${encodeURIComponent(cameraId)}/export?${search}`;
}

/** `X-Gaps`: start_us-end_us pairs, comma-separated; empty or absent is none. Pairs that do not read are left out. */
export function parseGaps(header: string | null): Range[] {
  if (!header) return [];
  const gaps: Range[] = [];
  for (const pair of header.split(',')) {
    const match = /^\s*(-?\d+)-(-?\d+)\s*$/.exec(pair);
    if (!match) continue;
    const start = Number(match[1]);
    const end = Number(match[2]);
    if (Number.isSafeInteger(start) && Number.isSafeInteger(end) && end > start) gaps.push({ start_us: start, end_us: end });
  }
  return gaps;
}

/** How much time the gaps leave out. */
export function leftOutUs(gaps: readonly Range[]): number {
  return gaps.reduce((sum, gap) => sum + (gap.end_us - gap.start_us), 0);
}

/** A file name the person's system accepts: no path separators, reserved or control characters, trimmed. */
export function safeFileName(name: string): string {
  // eslint-disable-next-line no-control-regex
  const cleaned = name.replace(/[\u0000-\u001f\u007f/\\:*?"<>|]+/g, '-').replace(/\s+/g, ' ').trim().replace(/^\.+/, '');
  return cleaned || 'Camera';
}

/** "2026-12-15 11-44-02" in the server's time zone. */
function stamp(us: number, timeZone: string): string {
  const p = zonedParts(us, timeZone);
  const two = (n: number) => String(n).padStart(2, '0');
  return `${p.year}-${two(p.month)}-${two(p.day)} ${two(p.hour)}-${two(p.minute)}-${two(p.second)}`;
}

/** The browser saves what `href` gives under `fileName`: a link with a file name, clicked. */
export function download(href: string, fileName: string) {
  const link = document.createElement('a');
  link.href = href;
  link.download = fileName;
  link.rel = 'noopener';
  link.hidden = true;
  document.body.append(link);
  link.click();
  link.remove();
}

/** The same for a picture made here: its address is let go of a minute later. */
export function saveBlob(blob: Blob, fileName: string) {
  const url = URL.createObjectURL(blob);
  download(url, fileName);
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
}

/** "Front porch 2026-12-15 11-44-02.png": the camera's name and the picture's time. */
export function snapshotFileName(cameraName: string, ptsUs: number, timeZone: string): string {
  return safeFileName(`${cameraName} ${stamp(ptsUs, timeZone)}`) + '.png';
}

/** "Front porch 2026-12-15 11-44-02.mp4": the camera's name and the clip's start. */
export function clipFileName(cameraName: string, startUs: number, timeZone: string): string {
  return safeFileName(`${cameraName} ${stamp(startUs, timeZone)}`) + '.mp4';
}

/** "11:44:02–11:44:50", with the day before it when that is not today ("Yesterday 23:59:40–00:00:10"). */
export function spanText(range: Range, nowUs: number, timeZone: string): string {
  const day = formatDayLabel(range.start_us, nowUs, timeZone);
  const from = formatTime(range.start_us, timeZone, true);
  const to = formatTime(range.end_us, timeZone, true);
  return `${day === 'Today' ? '' : `${day} `}${from}–${to}`;
}

/**
 * The server's answer to an export's HEAD, or that it could not be reached. A refusal's code is its `X-Error-Code`
 * (a HEAD has no body), and a format change says where it is in `X-Format-Change-Us` (`changeUs`).
 */
export type ExportAnswer =
  | { readonly kind: 'ok'; readonly header: (name: string) => string | null }
  | { readonly kind: 'refused'; readonly status: number; readonly code: string | null; readonly changeUs?: number | null }
  | { readonly kind: 'unreachable' };

/** The refusal of an export's HEAD, read from its headers. */
export function refusal(status: number, header: (name: string) => string | null): ExportAnswer {
  const change = Number(header('X-Format-Change-Us'));
  return { kind: 'refused', status, code: header('X-Error-Code'), changeUs: header('X-Format-Change-Us') !== null && Number.isSafeInteger(change) ? change : null };
}

/** What the screen says after Save clip: the clip is being saved, or why not (and maybe a part that can be). */
export type SaveOutcome =
  | { readonly kind: 'saving'; readonly text: string; readonly fileName: string; readonly gaps: readonly Range[]; readonly next?: EventPart | null }
  | { readonly kind: 'failed'; readonly text: string; readonly offer: Range | null; readonly next?: EventPart | null };

export type SaveRequest = {
  readonly cameraId: string;
  readonly cameraName: string;
  readonly range: Range;
  readonly ability: ExportAbility;
  readonly nowUs: number;
  readonly timeZone: string;
  /** Asked for with its sound. */
  readonly sound?: boolean;
  /** This screen had an export accepted less than 10 s ago: a 429 may be that clip's own reservation (api.md). */
  readonly askedMomentsAgo?: boolean;
};

export type SaveDeps = {
  /** HEAD of the export, and the code of a refusal. */
  check(query: ExportQuery): Promise<ExportAnswer>;
  /** Hands the export to the browser to save under this name. */
  download(path: string, fileName: string): void;
};

/** The sentence while a clip saves: its camera and the interval exported, and what was left out. `sound`: the answer's `X-Sound`. */
export function savingText(name: string, exported: Range, gaps: readonly Range[], nowUs: number, timeZone: string, sound: string | null = null): string {
  const left = leftOutUs(gaps);
  const skipped = left > 0 ? ` · ${lengthText(left)} with no recording left out` : '';
  return `Saving ${name} ${spanText(exported, nowUs, timeZone)} · MP4${skipped}${sound === 'withheld' ? WITHOUT_SOUND : ''}`;
}

/** Bytes as people read them: "4.3 GB", "512 MB". */
function bytesText(bytes: number): string {
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1).replace(/\.0$/, '')} GB`;
  if (bytes >= 1e6) return `${Math.round(bytes / 1e6)} MB`;
  return `${Math.max(1, Math.round(bytes / 1e3))} kB`;
}

/** A length as words: "1 hour", "30 minutes", "1 hour 30 minutes", "45 seconds". */
function lengthText(us: number): string {
  const seconds = Math.round(us / 1e6);
  const [h, m, s] = [Math.floor(seconds / 3600), Math.floor((seconds % 3600) / 60), seconds % 60];
  const part = (n: number, unit: string) => (n ? `${n} ${unit}${n === 1 ? '' : 's'}` : '');
  return [part(h, 'hour'), part(m, 'minute'), part(s, 'second')].filter(Boolean).join(' ') || '0 seconds';
}

/** The sentence for a refusal or a failure, by status and code (api.md, the export and the error table). */
export function refusalText(answer: Exclude<ExportAnswer, { kind: 'ok' }>, request: SaveRequest): string {
  if (answer.kind === 'unreachable') return 'The server could not be reached. The clip was not saved.';
  const { status, code } = answer;
  const span = spanText(request.range, request.nowUs, request.timeZone);
  if (status === 409 && code === 'format_change') return 'This clip crosses a change in the camera’s video format, so it cannot be saved as one file.';
  if (status === 409 && code === 'range_gap') {
    return request.ability.skipGaps
      ? `Nothing was recorded in ${span}.`
      : 'This clip has a gap in the recording, and this server cannot leave gaps out of a clip. Try a shorter clip.';
  }
  if (status === 410) return 'Part of this clip is no longer on the server: older footage was removed to make room.';
  if (status === 413) {
    const { export_max_duration_us: duration, export_max_bytes: bytes, export_max_gaps: gaps } = request.ability.limits;
    const most = `${lengthText(duration)} of video or ${bytesText(bytes)}`;
    const left = request.ability.skipGaps && gaps ? `, with at most ${gaps} gaps left out` : '';
    return `This clip is too large for one file: the server saves at most ${most}${left}. Try a shorter clip.`;
  }
  if (status === 429) {
    return request.askedMomentsAgo
      ? 'The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.'
      : 'Another clip is still being saved. Try again when it has finished.';
  }
  if (status === 401) return 'Sign in again to save clips.';
  // The camera disabled or removed since the page drew it: its own words, never the generic ones.
  if (status === 409 && code === 'camera_disabled') return `${request.cameraName} was disabled, so this clip can’t be saved.`;
  if (status === 404) return `${request.cameraName} was removed, so this clip can’t be saved.`;
  if (status === 403) return 'This device may not save recordings of this camera.';
  if (status === 503) return 'The server is busy. Try again in a moment.';
  return `The clip could not be saved (the server answered ${status}${code ? ` ${code}` : ''}).`;
}

/**
 * Save clip: asks the server about the export, and either hands it to the browser to save (saying what was left out)
 * or says why not. A clip that crosses a change of format offers the part before the change, which the refusal names:
 * nothing more is asked (an accepted HEAD would hold this device's export slot for its GET, api.md).
 */
export async function saveClip(deps: SaveDeps, request: SaveRequest): Promise<SaveOutcome> {
  const query = exportQuery(request.range, request.ability, request.sound);
  const path = exportPath(request.cameraId, query);
  const answer = await deps.check(query);
  if (answer.kind === 'ok') {
    const gaps = parseGaps(answer.header('X-Gaps'));
    const start = Number(answer.header('X-Start-Us'));
    const end = Number(answer.header('X-End-Us'));
    const exported = Number.isSafeInteger(start) && Number.isSafeInteger(end) && end > start
      ? { start_us: start, end_us: end } : request.range;
    const fileName = clipFileName(request.cameraName, exported.start_us, request.timeZone);
    deps.download(path, fileName);
    return { kind: 'saving', text: savingText(request.cameraName, exported, gaps, request.nowUs, request.timeZone, answer.header('X-Sound')), fileName, gaps };
  }
  const text = refusalText(answer, request);
  if (!(answer.kind === 'refused' && answer.status === 409 && answer.code === 'format_change')) return { kind: 'failed', text, offer: null };
  const change = answer.changeUs ?? null;
  const offer = change !== null && change > request.range.start_us && change < request.range.end_us
    ? { start_us: request.range.start_us, end_us: change } : null;
  return offer
    ? { kind: 'failed', text: `${text} Save the part before it, ${spanText(offer, request.nowUs, request.timeZone)}?`, offer }
    : { kind: 'failed', text, offer: null };
}

// Save event: the event's range with
// 3 s either side, through the same request, refusals and words as Save clip. An event is what its row shows: a
// grouped row is saved whole, from its first clip's start to its last clip's end, since the row, the player's
// header and playback all treat it as one event; with gaps skipped, time with no recording between its clips is not in
// the file. An event that crosses a change of the camera's video format is saved in parts, one file each: the part
// before the change at once, and each later part when the person asks for it (its button), since this device's one
// export slot is the earlier part's until its download has finished (api.md).

/** Save event's margin either side of the event. */
export const EVENT_MARGIN_US = 3 * SEC_US;

/** An event as Save event saves it: its start, and its end or null while it is still going on. */
export type SavedEvent = { readonly startUs: number; readonly endUs: number | null };

/** A later part of an event that crosses a change of format: its range, and its number (2 for the second file). */
export type EventPart = { readonly range: Range; readonly part: number };

/** Why Save event is off for an event whose footage is no longer on the server. */
export const EVENT_GONE_TEXT = 'This event’s footage is no longer kept';
/** Why a Save clip length is off when its footage is no longer on the server: no event is involved. */
export const CLIP_GONE_TEXT = 'This footage is no longer kept';
/** Why Save event (or a clip length) is off for one longer than the server saves in one clip. */
export const TOO_LONG_TEXT = 'Longer than this server saves in one clip';

/** The oldest footage Save event goes by: the main stream's oldest when known, and whether main footage is known to be absent. */
export type SaveOldest = { readonly mainUs: number | null; readonly mainAbsent?: boolean };

/** Whether an event can be saved now: its range, or why not (shown as the control's tooltip; nothing is asked). */
export function eventSaveState(
  event: SavedEvent, nowUs: number, oldest: SaveOldest, ability: ExportAbility,
): { readonly kind: 'ready'; readonly range: Range } | { readonly kind: 'unavailable'; readonly reason: string } {
  const now = Math.round(nowUs);
  const padded = { start_us: Math.round(event.startUs - EVENT_MARGIN_US), end_us: Math.round((event.endUs ?? now) + EVENT_MARGIN_US) };
  return rangeSaveState(padded, nowUs, oldest, ability);
}

/**
 * The one check before any save of an event or of one of its later parts, from every control (the Save clip menu, the
 * events player's header, a toast's button): the range within the main stream's oldest footage and now, or why not.
 * Main footage known to be absent (the mirror has this camera's entry with sub footage only) leaves nothing; sub
 * footage alone does not count, since a clip is of the main stream.
 */
export function rangeSaveState(
  range: Range, nowUs: number, oldest: SaveOldest, ability: ExportAbility,
): { readonly kind: 'ready'; readonly range: Range } | { readonly kind: 'unavailable'; readonly reason: string } {
  if (oldest.mainAbsent) return { kind: 'unavailable', reason: EVENT_GONE_TEXT };
  const start = oldest.mainUs !== null ? Math.max(range.start_us, Math.round(oldest.mainUs)) : range.start_us;
  const end = Math.min(Math.round(nowUs), range.end_us);
  if (end <= start) return { kind: 'unavailable', reason: EVENT_GONE_TEXT };
  if (!clipFits(end - start, ability)) return { kind: 'unavailable', reason: TOO_LONG_TEXT };
  return { kind: 'ready', range: { start_us: start, end_us: end } };
}

/**
 * Whether a Save clip length can be saved now, around `atUs`: its range (`clipRange`), or why not. Too long for the
 * server whatever its place; else the same check as every save of an event (`rangeSaveState`), so a length greys out
 * when main footage is known to be absent or none is left before now (with clip wording), and nothing is asked.
 */
export function clipLengthState(
  atUs: number, lengthUs: number, nowUs: number, oldest: SaveOldest, ability: ExportAbility,
): { readonly kind: 'ready'; readonly range: Range } | { readonly kind: 'unavailable'; readonly reason: string } {
  if (!clipFits(lengthUs, ability)) return { kind: 'unavailable', reason: TOO_LONG_TEXT };
  const state = rangeSaveState(clipRange(atUs, lengthUs, nowUs, oldest), nowUs, oldest, ability);
  return state.kind === 'unavailable' && state.reason === EVENT_GONE_TEXT ? { kind: 'unavailable', reason: CLIP_GONE_TEXT } : state;
}

/** The heading over the Save menu's clip lengths. The apps have the same (`SaveWords`). */
export const saveHeading = (time: string): string => `Save around ${time}`;

export type SnapshotItem = { readonly label: string; readonly boxes: boolean | null; readonly enhanced?: boolean; readonly whole?: boolean };

/**
 * The Save menu's snapshots: one as the Snapshot button makes it, and where the camera has boxes one the other way
 * round. `boxes` is what goes to the snapshot; null for the button's own way. While an enhanced picture is shown it is
 * first, as the button saves it then, and the picture under it is still there to be saved. All of them save the part on the
 * screen while the picture is zoomed, so the whole picture is there too then, last.
 */
export function snapshotItems(input: { readonly still: boolean; readonly detects: boolean; readonly boxesOn: boolean; readonly enhanced?: boolean; readonly zoomed?: boolean }): SnapshotItem[] {
  if (input.zoomed) return [...snapshotItems({ ...input, zoomed: false }), { label: 'Whole picture', boxes: input.boxesOn, whole: true }];
  if (input.still) return [{ label: 'Save stored still', boxes: null }];
  if (input.enhanced) return [{ label: 'Enhanced picture', boxes: null, enhanced: true }, { label: 'Original picture', boxes: input.boxesOn }];
  const own = { label: 'Snapshot', boxes: null };
  return input.detects ? [own, { label: input.boxesOn ? 'Snapshot without boxes' : 'Snapshot with boxes', boxes: !input.boxesOn }] : [own];
}

/** A Save clip length. `off`: why the length cannot be saved now (too long, its footage gone), or null when it can. */
export type SaveLength = { readonly label: string; readonly us: number; readonly off: string | null };

/** What the Save menu offers and does, in the timeline's row and in the play bar alike (`SaveMenu.svelte`). */
export type SaveOffer = {
  /** The time the lengths are saved around, as the timeline says it. */
  readonly time: string;
  /** A still is on screen: the menu says it saves the recorded video around this time, not the still. */
  readonly overStill: boolean;
  readonly snapshots: readonly SnapshotItem[];
  /** A picture is on screen, and no snapshot under way. */
  readonly canSnapshot: boolean;
  readonly onsnapshot: (from?: HTMLElement, boxes?: boolean, whole?: boolean) => void;
  /**
   * Save event's item, first of the clips ("Event 11:44:05–11:44:47"), while an event is selected or playing; null when
   * there is none. `eventOff`: why it cannot be saved now (its footage no longer kept, longer than the server saves in
   * one clip), shown as its tooltip, or null when it can. `eventHint`: its tooltip when it can, when not the whole
   * event's (a later part's).
   */
  readonly eventLabel: string | null;
  readonly eventOff: string | null;
  readonly eventHint: string | null;
  readonly onevent: () => void;
  readonly lengths: readonly SaveLength[];
  readonly onlength: (lengthUs: number) => void;
  /** With sound, or null where there is none to save; `soundNote` is said in its place where the camera records its sound and there is none here. */
  readonly sound: boolean | null;
  readonly soundNote: string | null;
  readonly onsound: (on: boolean) => void;
  /** Opens the sheet that sends a clip with a link; missing where this person can't, or there is nothing to send. */
  readonly onsendlink?: () => void;
  /** A save is under way: the button waits. */
  readonly busy: boolean;
  /** The menu opens: what it knows of the sound is brought up to now. */
  readonly onopen: () => void;
};

/** The Save menu's item for the event: "Event 11:44:05–11:44:47", the day first when not today, "–now" while going on. */
export function eventItemText(event: SavedEvent, nowUs: number, timeZone: string): string {
  if (event.endUs !== null) return `Event ${spanText({ start_us: event.startUs, end_us: event.endUs }, nowUs, timeZone)}`;
  const day = formatDayLabel(event.startUs, nowUs, timeZone);
  return `Event ${day === 'Today' ? '' : `${day} `}${formatTime(event.startUs, timeZone, true)}–now`;
}

/** A refusal worth asking again for a later part: the slot still held by the part before, a busy server, no answer. */
function passing(answer: ExportAnswer | null): boolean {
  return answer?.kind === 'unreachable' || (answer?.kind === 'refused' && (answer.status === 429 || answer.status === 503));
}

/**
 * Save event, or one of its later parts (`part` above 1): asks for the range as Save clip does. When the range crosses
 * a change of format, the part before the change (which the refusal names) is asked for and saved at once, and the
 * rest is offered as the next part; nothing beyond it is asked, since the part being saved holds this device's export
 * slot. A later part refused while that slot may still be held (429), or while the server is busy or unreachable, keeps
 * its offer, so the person can ask again: whichever of its HEADs was refused (the whole of it, or the part before a
 * further change).
 */
export async function saveEvent(deps: SaveDeps, request: SaveRequest, part = 1): Promise<SaveOutcome> {
  let answer: ExportAnswer | null = null;
  const asking: SaveDeps = { ...deps, check: async (query) => (answer = await deps.check(query)) };
  const whole = await saveClip(asking, request);
  const of = (text: string) => (part > 1 ? `${text} · part ${part} of the event` : text);
  if (whole.kind === 'saving') return { ...whole, text: of(whole.text), next: null };
  if (whole.offer === null) {
    return { ...whole, next: part > 1 && passing(answer) ? { range: request.range, part } : null };
  }
  const changeUs = whole.offer.end_us;
  const before = await saveClip(asking, { ...request, range: whole.offer });
  // A later part refused for a while here too keeps its offer, the same part and range.
  if (before.kind !== 'saving') return { ...before, offer: null, next: part > 1 && passing(answer) ? { range: request.range, part } : null };
  const at = formatTime(changeUs, request.timeZone, true);
  return {
    ...before,
    text: `${before.text} · part ${part} of the event: the camera’s video format changes at ${at}`,
    next: { range: { start_us: changeUs, end_us: request.range.end_us }, part: part + 1 },
  };
}

/** A row as Save event reads it: its incidents and its span (`EventRow`'s fields). */
export type RowSpan = {
  readonly members: readonly { readonly id: string; readonly start_us: number; readonly end_us?: number | null }[];
  readonly startUs: number;
  readonly endUs: number | null;
  readonly active: boolean;
};

/**
 * A row as the event Save event saves: one span from all its members, the earliest start to the latest end, open-ended
 * while any goes on. Not the row's own start: that is its first member's in activity order, and a pre-roll changed
 * between two clips can give a later member an earlier start.
 */
export function rowEvent(row: RowSpan): SavedEvent {
  let startUs = row.startUs;
  let endUs: number | null = row.endUs;
  for (const member of row.members) {
    startUs = Math.min(startUs, member.start_us);
    const end = member.end_us ?? null;
    endUs = end === null || endUs === null ? null : Math.max(endUs, end);
  }
  return { startUs, endUs: row.active ? null : endUs };
}

/**
 * How the selected incident was picked, which decides what Save event saves: a row of a list
 * (the camera's own list and its ↑ ↓, or the events browser's row its player opened) saves the whole row; a clip on its
 * own (a mark on the track, or an incident named by the address) saves only that clip. `row` is the row as picked.
 */
export type SavePick =
  | { readonly kind: 'row'; readonly id: string; readonly row: RowSpan | null }
  | { readonly kind: 'clip'; readonly id: string; readonly target: EventTarget };

/** What `eventSaveTarget` goes by: the selection and how it was picked, the rows shown, the track, the playhead. */
export type SaveInput = {
  readonly selectedId: string | null;
  readonly embeddedRow?: RowSpan | null;
  readonly pick?: SavePick | null;
  readonly rows: readonly RowSpan[];
  readonly events: readonly TimelineEvent[];
  readonly playheadUs: number | null;
};

/** What Save event saves, and what it is: a row (its incidents' IDs) or a clip on its own (its ID). */
export type SaveTarget = { readonly event: SavedEvent; readonly kind: 'row' | 'clip'; readonly ids: readonly string[] };

/**
 * The event Save event saves. A selected incident picked as a row saves its row, one span from all its members
 * (`rowEvent`): the embedding events browser's row when that holds it (the row the player's header shows), else the
 * row of the camera's own list that holds it, else the row as it was picked (a filter has hidden it since; each clip
 * as the track has it now), else the incident alone as the track has it. One picked as a clip saves that clip only:
 * as the track has it now (its end once it ends), else as it was picked. A selection with no pick recorded counts as a
 * row. With nothing selected, away from live, the event under the playhead (the newest that started at or before it
 * and has not ended before it; a mark on the track, not plain motion), with its row when a row is shown for it (the
 * embedding browser's, else the camera's list's), else the incident. Null when there is none.
 * What it is comes with it, for what is kept of a save between parts (`PendingParts`).
 */
export function eventSaveTarget(input: SaveInput): SaveTarget | null {
  const rowOf = (id: string) => input.rows.find((row) => row.members.some((member) => member.id === id));
  const ofEvent = (event: TimelineEvent): SaveTarget => ({ event: { startUs: event.startUs, endUs: event.active ? null : event.endUs }, kind: 'clip', ids: [event.id] });
  const ofRow = (row: RowSpan): SaveTarget => ({ event: rowEvent(row), kind: 'row', ids: row.members.map((member) => member.id) });
  const onTrack = (id: string) => input.events.find((candidate) => candidate.id === id);
  const asTrackHas = (row: RowSpan): RowSpan => {
    const members = row.members.map((member) => {
      const event = onTrack(member.id);
      return event ? { id: member.id, start_us: event.startUs, end_us: event.active ? null : event.endUs } : member;
    });
    const open = members.some((member) => member.end_us == null);
    return { members, startUs: row.startUs, endUs: open ? null : Math.max(...members.map((member) => member.end_us!)), active: open };
  };
  const id = input.selectedId;
  if (id !== null) {
    const pick = input.pick?.id === id ? input.pick : null;
    if (pick?.kind === 'clip') {
      const event = onTrack(id);
      if (event) return ofEvent(event);
      return { event: { startUs: pick.target.startUs, endUs: pick.target.active ? null : pick.target.endUs }, kind: 'clip', ids: [id] };
    }
    if (input.embeddedRow?.members.some((member) => member.id === id)) return ofRow(input.embeddedRow);
    const row = rowOf(id);
    if (row) return ofRow(row);
    // The row as it was picked, when the list no longer shows it (a filter hid it): still the group, each clip as the
    // track has it now.
    if (pick?.kind === 'row' && pick.row?.members.some((member) => member.id === id)) return ofRow(asTrackHas(pick.row));
    const event = onTrack(id);
    return event ? ofEvent(event) : null;
  }
  const at = input.playheadUs;
  if (at === null) return null;
  let under: TimelineEvent | null = null;
  for (const event of input.events) {
    if (isPlainMotion(event) || event.startUs > at || (!event.active && event.endUs < at)) continue;
    if (!under || event.startUs > under.startUs) under = event;
  }
  if (!under) return null;
  const playing = under.id;
  if (input.embeddedRow?.members.some((member) => member.id === playing)) return ofRow(input.embeddedRow);
  const row = rowOf(playing);
  return row ? ofRow(row) : ofEvent(under);
}
