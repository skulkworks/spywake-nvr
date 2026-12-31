// The clock and the name a camera writes into its own video, for Settings: which cameras the server has seen do it, and
// turning them off on any number of cameras. A camera-text plan holds one camera, so they are read one after another, and
// after the person's one confirmation changed one after another: each is checked by the server before the next one's
// picture may go away. A camera that fails keeps its own line and the rest go on.
import { writable } from 'svelte/store';
import type { Health, VideoOutcome } from '../../lib/sw/api';
import { cameraTextRequest, cameraTextReview } from './camera-text-plan';
import type { EngineContext } from './engine';
import { applyPlan, previewPlan, type PlanClient } from './video-plan-run';

/** What a camera adds, in words, or null for nothing known. */
const both = (clock: boolean, name: boolean) => (clock && name ? 'clock and name' : clock ? 'clock' : name ? 'name' : null);

/**
 * The cameras turned off here, each with its health as it was then. The server tells of health once a minute when nothing
 * else changes, so what it said before says nothing of the camera now.
 */
export const turnedOff = writable<ReadonlyMap<string, Pick<Health, 'streams'> | undefined>>(new Map());

/** What the server last saw the camera add, without asking it; null also when it can't tell, or a change is being checked. */
export function seenInVideo(health: Pick<Health, 'streams'> | undefined, before?: Pick<Health, 'streams'>): string | null {
  if (health === before) return null;
  const streams = [health?.streams.main, health?.streams.sub].filter((stream) => stream && !stream.warnings?.includes('osd_refresh_pending'));
  const has = (kind: string) => streams.some((stream) => stream!.osd_rects?.some((rect) => rect.kind === kind));
  return both(has('clock'), has('title'));
}

/** Where one camera is. `rest`: what else it may add that the server can't change. */
export type OffRow =
  | { readonly kind: 'waiting' | 'reading' | 'applying' | 'manual' }
  | { readonly kind: 'on'; readonly adds: string; readonly rest: string | null }
  | { readonly kind: 'off'; readonly rest: string | null }
  /** `saved`: false when the server couldn't keep it as the camera's setting too. */
  | { readonly kind: 'done'; readonly rest: string | null; readonly saved: boolean }
  | { readonly kind: 'unread' | 'failed'; readonly why: string };

/** Its line in the sheet. A row that needs the camera's web page says so (`needsWebPage`), and the sheet links to it. */
export function offWords(row: OffRow): string {
  switch (row.kind) {
    case 'waiting': return 'Waiting…';
    case 'reading': return 'Reading…';
    case 'applying': return 'Turning off and checking its picture…';
    case 'on': return `Adds its ${row.adds}.${restWords(row.rest)}`;
    case 'off': return `Already off.${restWords(row.rest)}`;
    case 'done': return `Turned off.${row.saved ? '' : ' The server couldn’t save that with the camera’s settings.'}${restWords(row.rest)}`;
    case 'manual': return 'Can’t be changed from here, only in the camera’s own settings.';
    default: return row.why;
  }
}
const restWords = (rest: string | null) => (rest ? ` If it adds its ${rest} too, that can only be turned off in the camera’s own settings.` : '');
export const needsWebPage = (row: OffRow) => row.kind === 'manual' || ('rest' in row && row.rest !== null);

const NO_ANSWER = 'The camera didn’t answer.';
const UNREAD = 'Its settings couldn’t be read.';
const NO_LOGIN = 'The camera doesn’t take the login the server has for it.';
const WHY: Readonly<Record<string, string>> = {
  camera_unavailable: NO_ANSWER, login_refused: NO_LOGIN, no_usable_credential: NO_LOGIN, login_suspended: NO_LOGIN,
};
const SERVER_AWAY = 'Nothing was sent: the server isn’t answering.';
const CHANGED = 'Not turned off: its settings changed after they were read.';
const NOT_CHANGED = 'Not turned off: the server couldn’t change it.';
const UNKNOWN = 'The server couldn’t confirm this one. Look at the camera’s picture.';

/** What a camera's reading says. */
export function readRow(outcome: VideoOutcome | undefined): OffRow {
  const review = cameraTextReview(outcome);
  if (review === 'manual') return { kind: 'manual' };
  if (review === 'retry') return { kind: 'unread', why: WHY[outcome?.warnings[0] ?? ''] ?? UNREAD };
  const fields = (outcome?.channels ?? []).flatMap((channel) => channel.fields).filter(({ current }) => current?.value !== false);
  const has = (supported: boolean, key: string) => fields.some((field) => field.supported === supported && field.requested.key === key);
  const rest = both(has(false, 'osd_clock'), has(false, 'osd_title'));
  const adds = both(has(true, 'osd_clock'), has(true, 'osd_title'));
  return review === 'ready' && adds ? { kind: 'on', adds, rest } : { kind: 'off', rest };
}

/** What a finished change says: the worst of the camera's channels. */
export function doneRow(outcome: VideoOutcome | undefined, rest: string | null): OffRow {
  const states = (outcome?.channels ?? []).map(({ state }) => state);
  if (states.includes('verified') && states.every((state) => state === 'verified' || state === 'unsupported')) {
    return { kind: 'done', rest, saved: !outcome?.own_save || outcome.own_save.result === 'saved' };
  }
  if (states.includes('restored')) return { kind: 'failed', why: 'Not turned off: the camera didn’t keep the change, so it was put back as it was.' };
  if (states.includes('stale')) return { kind: 'failed', why: CHANGED };
  if (states.length && states.every((state) => state === 'failed' || state === 'ready' || state === 'verified' || state === 'unsupported')) return { kind: 'failed', why: NOT_CHANGED };
  return { kind: 'failed', why: UNKNOWN };
}

/** A reading takes the server up to half a minute for a camera that is away. */
const READ_MS = 60_000;
/** A reading older than this is read again before it is used: the server keeps one for five minutes. */
const FRESH_MS = 240_000;
/** How long one camera is followed after its change is sent: two channels, each with its check and its way back. */
const FOLLOW_MS = 480_000;

type On = Extract<OffRow, { kind: 'on' }>;

/** The cameras of one open sheet. Ending its scope sends nothing more; a change already sent goes on at the server. */
export class TextOff {
  #rows: ReadonlyMap<string, OffRow> = new Map();
  /** The readings that can be used, each once. */
  readonly #plans = new Map<string, { readonly plan: string; readonly at: number; readonly row: On }>();

  constructor(private readonly context: EngineContext, private readonly client: PlanClient,
    /** The camera's settings version now. */
    private readonly version: (id: string) => number | undefined,
    private readonly shown: (rows: ReadonlyMap<string, OffRow>) => void) {}

  /** Reads the cameras, one after another. Changes nothing on them. */
  async read(ids: readonly string[]): Promise<void> {
    this.#set(ids, { kind: 'waiting' });
    for (const id of ids) if (!await this.#read(id)) return this.#stopped(ids);
  }

  /** Turns the text off on those of the cameras that were read as adding some, one after another. */
  async apply(ids: readonly string[]): Promise<void> {
    const wanted = ids.filter((id) => this.#plans.has(id));
    this.#set(wanted, { kind: 'waiting' });
    for (const id of wanted) {
      if (Date.now() - this.#plans.get(id)!.at > FRESH_MS && !await this.#read(id)) return this.#stopped(wanted);
      const on = this.#plans.get(id);
      if (!on) continue;
      this.#plans.delete(id);
      this.#set([id], { kind: 'applying' });
      const answer = await applyPlan(this.context, this.client, on.plan, { followMs: FOLLOW_MS });
      if (answer.kind === 'forbidden' || answer.kind === 'stopped') return this.#stopped(wanted);
      this.#set([id], answer.kind === 'finished' ? doneRow(answer.plan.value.outcomes[0], on.row.rest) : {
        kind: 'failed',
        why: answer.kind === 'offline' ? SERVER_AWAY : answer.kind === 'unknown' ? UNKNOWN
          : answer.code === 'stale_plan' || answer.code === 'expired' ? CHANGED : NOT_CHANGED,
      });
    }
  }

  /** False once nothing more may be sent. */
  async #read(id: string): Promise<boolean> {
    this.#plans.delete(id);
    this.#set([id], { kind: 'reading' });
    const version = this.version(id);
    const at = Date.now();
    const answer = version === undefined ? null
      : await previewPlan({ ...this.context, timeoutMs: READ_MS }, this.client, cameraTextRequest(id, version));
    if (answer?.kind === 'forbidden' || answer?.kind === 'stopped') return false;
    const row: OffRow = answer?.kind === 'plan' ? readRow(answer.plan.value.outcomes[0])
      : { kind: 'unread', why: answer?.kind === 'offline' ? SERVER_AWAY : UNREAD };
    if (answer?.kind === 'plan' && row.kind === 'on') this.#plans.set(id, { plan: answer.plan.id, at, row });
    this.#set([id], row);
    return true;
  }

  #set(ids: readonly string[], row: OffRow) {
    this.#rows = new Map([...this.#rows, ...ids.map((id) => [id, row] as const)]);
    this.shown(this.#rows);
  }

  /** The sheet closed, or this person may no longer change the server. */
  #stopped(ids: readonly string[]) {
    this.#set(ids.filter((id) => working(this.#rows.get(id))), { kind: 'failed', why: 'Stopped.' });
  }
}

/** The camera's turn is to come, or is now. */
export const working = (row: OffRow | undefined) => row?.kind === 'waiting' || row?.kind === 'reading' || row?.kind === 'applying';
