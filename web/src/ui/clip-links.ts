// Sending a clip with a link, in words and without a page: what can be sent, how a link stands, what came of a request,
// and the list read again while somebody looks at it. The sheet is `SendLinkSheet.svelte`, the rows `ClipLinkRows.svelte`.
//
// The link is a password: it is copied or shared when somebody asks for that, and never shown or written anywhere else.
import { writable, type Readable } from 'svelte/store';
import type { ClipLink, Info, Range, Session } from '../lib/sw/api';
import { describe, type Control, type Result } from '../lib/sw/control';
import {
  CLIP_LENGTHS, clipLengthState, eventSaveState, TOO_LONG_TEXT, type ExportAbility, type SavedEvent, type SaveOldest,
} from './camera-save';
import { LINK_HAS_SOUND } from './recorded-sound';
import type { RowLine } from './settings/lines';
import { formatDayLabel, formatTime } from './timeline/timezone';
import { SEC_US } from './timeline/units';

/** Clips can be sent: our service offers it to this server, which has Spywake+. */
export const CLIP_LINKS_CAPABILITY = 'server.clip_links.v1';
/** The links that are out can be seen and ended, also once no more can be made. */
export const CLIP_LINKS_LIST_CAPABILITY = 'server.clip_links.list.v1';

export const SEND_A_LINK = 'Send a link…';
export const SEND_TITLE = 'Send a link';
export const SEND_NOTE = 'Anyone with the link can watch this clip until then. It is locked on your server first, so we can’t watch it.';
export const PREPARING = 'Preparing the video…';
export const MEANWHILE = 'You can close this. It goes on by itself, and the link will be here under Your links.';
export const NOT_EVERYWHERE = 'May not play in every browser.';
/** Instead of Copy Link, for a link that works but isn't given to somebody who may no longer play the camera back. */
export const NO_COPY = 'You can’t copy it, because you can’t see this camera’s recordings at the moment.';
export const END_TITLE = 'End this link?';
export const END_TEXT = 'The link stops at once. Whoever has saved the video keeps it.';
export const CAN_SEND_TITLE = 'Can send clips with a link';
export const CAN_SEND_HELP = 'Of the cameras whose recordings they can see. Anyone with such a link can watch the clip.';
export const PLUS_LINKS_TITLE = 'Clips sent with a link';
export const PLUS_LINKS_HELP = 'Send a recording to anyone. They watch it in any browser, without an account.';

/** Whether this person can send clips from this server: without it, nothing of it is shown. */
export const sendsLinks = (recorder: { readonly info: Pick<Info, 'capabilities'>; readonly session: Pick<Session, 'may_send_links'> } | null): boolean =>
  recorder !== null && recorder.info.capabilities.includes(CLIP_LINKS_CAPABILITY) && recorder.session.may_send_links === true;

// --- What to send ----------------------------------------------------------------------------------------------------

/** What the sheet is opened with: a moment of a camera, and the event that is meant, if one is. */
export type ClipSource = {
  readonly cameraId: string;
  readonly cameraName: string;
  /** What the lengths are cut around. */
  readonly atUs: number;
  readonly event: SavedEvent | null;
  readonly oldest: SaveOldest;
};

export type ClipChoice = {
  readonly value: string;
  readonly label: string;
  readonly range: Range | null;
  /** Why it can't be sent, or null when it can. */
  readonly off: string | null;
};

/** The longest clip a link is made for. */
const MAX_US = 600 * SEC_US;
const TOO_LONG = 'Longer than the 10 minutes a link can hold';

/** The event, where there is one, and the lengths of Save clip, by the same checks as a save. */
export function clipChoices(source: ClipSource, nowUs: number, ability: ExportAbility | null): ClipChoice[] {
  const choice = (value: string, label: string, state: ReturnType<typeof eventSaveState> | null): ClipChoice => {
    if (state?.kind !== 'ready') return { value, label, range: null, off: state?.reason ?? TOO_LONG_TEXT };
    const { start_us, end_us } = state.range;
    return end_us - start_us > MAX_US ? { value, label, range: null, off: TOO_LONG } : { value, label, range: state.range, off: null };
  };
  return [
    ...(source.event ? [choice('event', 'The event', ability && eventSaveState(source.event, nowUs, source.oldest, ability))] : []),
    ...CLIP_LENGTHS.map(({ label, us }) => choice(label, label, ability && clipLengthState(source.atUs, us, nowUs, source.oldest, ability))),
  ];
}

/** What is chosen at first: the event, or the shortest length there is. */
export const firstChoice = (choices: readonly ClipChoice[]): string => (choices.find((each) => each.off === null) ?? choices[0]).value;

/** What was chosen, or what is chosen at first once that can't be sent any more. */
export const stillChoice = (choices: readonly ClipChoice[], chosen: string): ClipChoice =>
  choices.find((each) => each.value === chosen && each.off === null) ?? choices.find((each) => each.value === firstChoice(choices))!;

export const DAYS = [{ value: '1', label: '1 day' }, { value: '7', label: '7 days' }, { value: '30', label: '30 days' }] as const;

/** What came of asking for a link that wasn't made: in words, and the part of the clip that can be sent. */
export function refusedWords(result: Exclude<Result<unknown>, { ok: true }>, cameraName: string, range: Range): { readonly text: string; readonly offer: Range | null } {
  const only = (text: string) => ({ text, offer: null });
  if (result.kind === 'network') return only('The server could not be reached. Try again.');
  if (result.kind !== 'api') return only(describe(result));
  switch (result.code) {
    case 'format_change': {
      const at = result.changeUs;
      return {
        text: 'The camera’s video format changes during this clip, so it can’t be sent as one.',
        offer: at !== undefined && at > range.start_us && at < range.end_us ? { start_us: range.start_us, end_us: at } : null,
      };
    }
    case 'range_gap': return only('Nothing was recorded in this time.');
    case 'expired': return only('This recording is no longer kept.');
    case 'forbidden': return only('You can no longer send clips from this server.');
    case 'not_found': return only(`${cameraName} was removed, or you can no longer see its recordings.`);
    case 'camera_disabled': return only(`${cameraName} was disabled, so this clip can’t be sent.`);
    case 'unavailable': return only('The server is busy. Try again in a moment.');
    default: return only(describe(result));
  }
}

// --- How a link stands -----------------------------------------------------------------------------------------------

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;

/** "38 s", "2 min", "2 min 5 s". */
function lengthText(us: number): string {
  const seconds = Math.max(1, Math.round(us / SEC_US));
  const [minutes, rest] = [Math.floor(seconds / 60), seconds % 60];
  return [minutes ? `${minutes} min` : '', rest ? `${rest} s` : ''].filter(Boolean).join(' ');
}

/** "Driveway, Fri 1 Jan 14:05, 2 min" */
export const linkTitle = (link: Pick<ClipLink, 'camera_name' | 'start_us' | 'end_us'>, nowUs: number, zone: string): string =>
  `${link.camera_name}, ${formatDayLabel(link.start_us, nowUs, zone)} ${formatTime(link.start_us, zone)}, ${lengthText(link.end_us - link.start_us)}`;

/** "34 of 60 MB" */
export function sentText(sent: number, total: number): string {
  const [unit, name] = total >= 1e9 ? [1e9, 'GB'] : [1e6, 'MB'];
  const text = (bytes: number) => (bytes / unit).toFixed(total / unit < 10 ? 1 : 0);
  return `${text(sent)} of ${text(total)} ${name}`;
}

/** A day inside a sentence: "today", "yesterday", "on Fri 8 Jan". */
function onDay(us: number, nowUs: number, zone: string): string {
  const day = formatDayLabel(us, nowUs, zone);
  return day === 'Today' || day === 'Yesterday' ? day.toLowerCase() : `on ${day}`;
}

/** "Your link is ready. It stops on Fri 8 Jan at 14:05." */
export const readyWords = (link: Pick<ClipLink, 'stops_at_us'>, nowUs: number, zone: string): string =>
  `Your link is ready.${link.stops_at_us === undefined ? '' : ` It stops ${onDay(link.stops_at_us, nowUs, zone)} at ${formatTime(link.stops_at_us, zone)}.`}`;

/** "Stops in 6 days." */
function stopsIn(us: number): string {
  const minutes = Math.max(1, Math.round(us / (60 * SEC_US)));
  const hours = Math.round(minutes / 60);
  if (minutes < 60) return `Stops in ${plural(minutes, 'minute')}.`;
  return hours < 48 ? `Stops in ${plural(hours, 'hour')}.` : `Stops in ${plural(Math.round(hours / 24), 'day')}.`;
}

/** "Opened 3 times, last today at 15:20." */
function openedWords(link: Pick<ClipLink, 'opened' | 'last_opened_at_us'>, nowUs: number, zone: string): string {
  if (!link.opened) return 'Not opened yet.';
  const at = link.last_opened_at_us;
  const when = at === undefined ? '' : `${onDay(at, nowUs, zone)} at ${formatTime(at, zone)}`;
  const last = when && (link.opened === 1 ? `, ${when}` : `, last ${when}`);
  return `Opened ${link.opened === 1 ? 'once' : `${link.opened} times`}${last}.`;
}

/** How a link stands, under its title. `who`: with the person who made it, where everybody's are listed. */
export function linkWords(link: ClipLink, nowUs: number, zone: string, who = false): string {
  const maker = link.mine ? 'Made by you.' : `Made by ${link.made_by ?? 'somebody who was removed'}.`;
  const states = {
    preparing: () => [PREPARING],
    uploading: () => [`Uploading, ${sentText(link.sent_bytes, link.total_bytes)}`],
    ready: () => [
      link.stops_at_us === undefined ? '' : stopsIn(link.stops_at_us - nowUs), openedWords(link, nowUs, zone), link.plays_everywhere ? '' : NOT_EVERYWHERE,
      link.sound ? LINK_HAS_SOUND : '',
    ],
    failed: () => ['This link wasn’t made.'],
  };
  return [who ? maker : '', ...states[link.state]()].filter(Boolean).join(' ');
}

/** Why a link that works can't be copied. */
export const copyNote = (link: Pick<ClipLink, 'state' | 'link'>): string | null => (link.state === 'ready' && !link.link ? NO_COPY : null);

/** What holds a link up, or why there is none. */
export const linkLine = (link: Pick<ClipLink, 'state' | 'problem'>): RowLine | null =>
  (link.problem ? { tone: link.state === 'failed' ? 'bad' : 'slow', text: link.problem.message } : null);

/** What its last button does: a link that works is ended after a question, one on its way stopped, a failed one put away. */
export const endLabel = ({ state }: Pick<ClipLink, 'state'>): string => (state === 'ready' ? 'End Link…' : state === 'failed' ? 'Remove' : 'Stop');

/** Shares a link through the system's own sheet. Whether it went; closing the sheet is no failure. */
export async function shareLink(url: string, browser: Pick<Navigator, 'share'> = navigator): Promise<boolean> {
  try { await browser.share({ url }); } catch (error) { return error instanceof DOMException && error.name === 'AbortError'; }
  return true;
}

// --- The list -------------------------------------------------------------------------------------------------------

/** How long until the list is read again: soon while one is on its way. */
export function readAgainMs(links: readonly Pick<ClipLink, 'state' | 'original_ready' | 'problem'>[] | null): number {
  if (!links) return 5_000;
  if (links.some(({ state }) => state === 'preparing' || state === 'uploading')) return 1_000;
  return links.some((link) => link.state === 'ready' && !link.original_ready && !link.problem) ? 5_000 : 15_000;
}

/** The links as the server last gave them, read again while somebody looks. */
export class LinkList {
  private readonly held = writable<readonly ClipLink[] | null>(null);
  readonly links: Readable<readonly ClipLink[] | null> = this.held;
  private now: readonly ClipLink[] | null = null;
  private reading: AbortController | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private looking = false;

  /** `refused`: the server said this person may not, or isn't signed in any more. It isn't asked again then. */
  constructor(private readonly client: Pick<Control, 'clipLinks'>, private readonly refused: () => void = () => {}) {}

  /** Reads now and again and again, until the function returned is called. */
  look(): () => void {
    this.looking = true;
    void this.read();
    return () => {
      this.looking = false;
      this.stop();
    };
  }

  private stop() {
    clearTimeout(this.timer);
    this.reading?.abort();
    this.reading = null;
  }

  private async read() {
    this.stop();
    if (!this.looking) return;
    const reading = this.reading = new AbortController();
    const result = await this.client.clipLinks(reading.signal);
    if (this.reading !== reading) return;
    this.reading = null;
    if (result.ok) this.set(result.value.links);
    else if (result.kind === 'api' && (result.status === 401 || result.status === 403)) return this.refused();
    this.timer = setTimeout(() => void this.read(), readAgainMs(this.now));
  }

  private set(links: readonly ClipLink[]) {
    this.now = links;
    this.held.set(links);
  }

  /** One that was just made. A read under way, which may not have it, is dropped. */
  add(link: ClipLink) {
    this.set([link, ...(this.now ?? []).filter((each) => each.id !== link.id)]);
    void this.read();
  }

  /** One that was ended. */
  drop(id: string) {
    this.set((this.now ?? []).filter((each) => each.id !== id));
    void this.read();
  }
}
