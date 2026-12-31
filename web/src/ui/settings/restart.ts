// Restart recording, from Server → Health: the action (`POST /recorder/actions`
// with an Idempotency-Key, repeated only with the same key), Restarting… from the moment it is confirmed, then
// `/status` read every `RESTART_POLL_MS` until a stream is live since after the receipt's time (`startedSince`). Only
// that is evidence: without a receipt, or when no such start comes within `RESTART_WAIT_MS`, it says so plainly, and
// Check Again asks about the same action (for its receipt) or watches again. The kept key is replayed only within
// `RESTART_REPLAY_MS` of the first send, by this tab's own clock, and a replay the server refuses can't settle it: then
// it isn't known whether recording restarted, the key is dropped, and Restart… asks again.
// It belongs to its page's lifetime: once that ends nothing more is read and nothing is said. Plain TypeScript, tested
// with a fake clock.
import type { Status } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { action, type EngineContext, type Invocation, type Lifetime } from './engine';
import type { RowLine } from './lines';
import { startedSince } from './server';

/** How often `/status` is read while a restart is watched. The server samples it every second. */
export const RESTART_POLL_MS = 1_000;
/** How long a restart is watched for a newer start before the row says it hasn't come. */
export const RESTART_WAIT_MS = 30_000;
/** How long after the first send its key may be replayed: well inside the server's 24-hour receipt window. */
const RESTART_REPLAY_MS = 60 * 60_000;

export type RestartState =
  | { readonly kind: 'idle' }
  /** Sent, or its answer unclear: watching `/status` for a newer start. */
  | { readonly kind: 'restarting' }
  /** `/status` showed recording started again, in the sample taken at `atUs`. */
  | { readonly kind: 'restarted'; readonly atUs: number }
  /** No newer start within `RESTART_WAIT_MS`; `sent` is whether the server answered the request. */
  | { readonly kind: 'unconfirmed'; readonly sent: boolean }
  | { readonly kind: 'refused'; readonly text: string }
  /**
   * It isn't known whether recording restarted, and its key is dropped: the hour for asking about it passed (`expired`),
   * or the server refused the replay (`refused`). Restart… asks for a fresh confirmation.
   */
  | { readonly kind: 'unknown'; readonly why: 'expired' | 'refused' }
  /** Not sent: the server isn't answering. */
  | { readonly kind: 'offline' };

type RestartDeps = {
  readonly context: EngineContext;
  /** `POST /recorder/actions` with `{ action: "restart" }` and this key. */
  readonly send: (key: string, signal: AbortSignal) => Promise<Result<Status>>;
  /** `GET /status`. */
  readonly status: (signal: AbortSignal) => Promise<Result<Status>>;
  readonly onchange: (state: RestartState) => void;
  /** This tab's clock in ms, for the replay hour: monotonic by default, so a changed wall clock doesn't stretch it. */
  readonly now?: () => number;
};

export class Restart {
  #state: RestartState = { kind: 'idle' };
  #watch: { readonly stop: () => void } | null = null;
  /** The server's time on the receipt; null until one came. Only a start after it is evidence. */
  #since: number | null = null;
  #sent = false;
  /** The action whose receipt never came: Check Again asks about it with its own key. */
  #invocation: Invocation | null = null;
  /** When the first send went, by `now`: replays only within `RESTART_REPLAY_MS` of it. */
  #firstSent = 0;
  /** Sends of this action so far: a refusal after the first can't say whether that one restarted recording. */
  #sends = 0;
  #life: Lifetime | null = null;

  constructor(private readonly deps: RestartDeps) {}

  get state(): RestartState {
    return this.#state;
  }

  #set(state: RestartState): void {
    if (this.#life && !this.#life.alive) return;
    this.#state = state;
    this.deps.onchange(state);
  }

  /**
   * Sends the restart (after the person confirmed it), then watches for the newer start. Restarting… from the moment it
   * is called, before anything is awaited, so a second confirm meets a busy row.
   */
  async start(): Promise<void> {
    if (this.#state.kind === 'restarting') return;
    const { context } = this.deps;
    this.#life = context.lifetime?.() ?? null;
    this.#watch?.stop();
    this.#set({ kind: 'restarting' });
    this.#firstSent = this.#now();
    this.#sends = 0;
    await this.#send(undefined);
  }

  /**
   * After "hasn't come": watch again for a start after the receipt. Without a receipt, ask about the same action with its
   * key first: the server replays the receipt, and only then is a start measured.
   */
  checkAgain(): void {
    if (this.#state.kind !== 'unconfirmed') return;
    if (this.#since !== null) {
      this.#watchFor();
      return;
    }
    if (!this.#invocation) return;
    this.#set({ kind: 'restarting' });
    void this.#send(this.#invocation);
  }

  /** The page went: nothing more is read. */
  end(): void {
    this.#watch?.stop();
    this.#watch = null;
  }

  #now(): number {
    return this.deps.now?.() ?? performance.now();
  }

  #expired(): boolean {
    return this.#now() - this.#firstSent > RESTART_REPLAY_MS;
  }

  async #send(resume: Invocation | undefined): Promise<void> {
    const life = this.#life;
    const run = (key: string, signal: AbortSignal) => {
      this.#sends++;
      return this.deps.send(key, signal);
    };
    // The time is checked before every send, the engine's own repeats included.
    const outcome = await action<Status>(this.deps.context, run, { halt: () => this.#expired(), ...(resume ? { resume } : {}) });
    if (life && !life.alive) return;
    if (outcome.kind === 'unclear' && this.#expired()) {
      this.#invocation = null;
      this.#set({ kind: 'unknown', why: 'expired' });
      return;
    }
    switch (outcome.kind) {
      case 'done':
      case 'exists':
        // The receipt is the server's sample from just before the restart: a stream live since after it started again.
        this.#since = outcome.value.at_us;
        this.#sent = true;
        this.#invocation = null;
        this.#watchFor();
        return;
      case 'pending':
        // Taken, but without its receipt: nothing to measure from until Check Again gets it.
        this.#sent = true;
        this.#invocation = outcome.invocation;
        this.#set({ kind: 'unconfirmed', sent: true });
        return;
      case 'unclear':
        // It may have reached the server; without a receipt no sample is evidence either way.
        this.#sent = false;
        this.#invocation = outcome.invocation ?? null;
        this.#set({ kind: 'unconfirmed', sent: false });
        return;
      case 'refused':
        // A refused repeat says nothing about the send whose answer was lost.
        if (this.#sends > 1) {
          this.#invocation = null;
          this.#set({ kind: 'unknown', why: 'refused' });
          return;
        }
        this.#set({ kind: 'refused', text: `The server didn’t restart recording: ${outcome.message.replace(/\.$/, '')}.` });
        return;
      case 'offline':
        this.#set(resume ? { kind: 'unconfirmed', sent: this.#sent } : { kind: 'offline' });
        return;
      case 'forbidden':
      case 'stopped':
      case 'gone':
      case 'already-issued':
        this.#set({ kind: 'idle' });
        return;
    }
  }

  #watchFor(): void {
    const life = this.#life;
    const since = this.#since;
    if (since === null) return;
    this.#watch?.stop();
    this.#set({ kind: 'restarting' });
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const controller = new AbortController();
    const stop = () => {
      stopped = true;
      clearTimeout(timer);
      clearTimeout(deadline);
      controller.abort();
    };
    const off = life?.onEnd(stop);
    const watch = { stop: () => { stop(); off?.(); } };
    this.#watch = watch;
    const deadline = setTimeout(() => {
      if (stopped) return;
      watch.stop();
      this.#set({ kind: 'unconfirmed', sent: this.#sent });
    }, RESTART_WAIT_MS);
    const poll = () => {
      timer = setTimeout(async () => {
        if (stopped) return;
        const result = await this.deps.status(controller.signal);
        if (stopped) return;
        if (!result.ok && result.kind === 'api' && result.status === 403) {
          watch.stop();
          this.deps.context.forbidden?.();
          this.#set({ kind: 'idle' });
          return;
        }
        if (result.ok && startedSince(result.value, since)) {
          watch.stop();
          this.#set({ kind: 'restarted', atUs: result.value.at_us });
          return;
        }
        poll();
      }, RESTART_POLL_MS);
    };
    poll();
  }
}

/** The Recording row's line for a restart, or none. */
export function restartLine(state: RestartState): RowLine | null {
  switch (state.kind) {
    case 'restarted': return { tone: 'info', text: 'Recording started again.' };
    case 'unconfirmed': return state.sent
      ? { tone: 'slow', text: 'The server took the restart, but recording hasn’t been seen starting again yet.', action: { label: 'Check Again', kind: 'check-again' } }
      : { tone: 'bad', text: 'No answer from the server, so it isn’t known whether recording restarted.', action: { label: 'Check Again', kind: 'check-again' } };
    case 'unknown': return state.why === 'expired'
      ? { tone: 'bad', text: 'It isn’t known whether recording restarted, and it’s too late to ask the server about that request. Restart… asks again.' }
      : { tone: 'bad', text: 'It isn’t known whether recording restarted: the server couldn’t confirm the earlier request. Restart… asks again.' };
    case 'refused': return { tone: 'bad', text: state.text };
    default: return null;
  }
}
