// Talking through a camera: who gets the microphone button, what it and its bar say, and one bar from
// its opening to its end as a state machine, with no browser in it. The apps have the same words and rules, and both read
// `shared-fixtures/talk.json` in their tests.
import type { Session, TalkCommand, TalkReply, Talking } from '../lib/sw/api';
import { talkMessage, TALK_BLOCK, type TalkBlock } from '../lib/sw/talk-blocks';
import type { Microphone, MicrophoneEar, MicrophoneFault } from '../lib/sw/talk-microphone';

/** The server can take talk (`/info`). */
export const TALK_CAPABILITY = 'camera.talk';

/** Whether this person may talk through the camera: hearing it doesn't include that. An admin may through every one. */
export function talkingAllowed(session: Pick<Session, 'role' | 'grants'> | null, cameraId: string, known = true): boolean {
  if (!session || !known) return false;
  return session.role === 'admin' || session.grants.some((grant) => grant.camera_id === cameraId && grant.live && grant.talk === true);
}

/** Whether there is a microphone button: `talk` is the catalog's word, `live` that the timeline is, `alone` that the camera is opened by itself. */
export const talkOffered = (has: { capability: boolean; talk: boolean | null | undefined; allowed: boolean; live: boolean; alone: boolean }): boolean =>
  has.capability && has.talk === true && has.allowed && has.live && has.alone;

// The words -------------------------------------------------------------------------------------------------------------

export const TALK = 'Talk';
export const HOLD = 'Hold to Talk';
export const SPOKEN_HINT = 'Press to start talking, and again to stop';
export const SOUND_MUTED = 'Muted while you talk';
export const TALK_GONE = 'Talking isn’t available on this camera any more';
export const isTalking = (name: string) => `${name} is talking`;

const NO_RIGHT = 'You can’t talk through this camera any more', SPEAKER_OFF = 'This camera’s speaker is off';
const REFUSED = {
  forbidden: NO_RIGHT, off: SPEAKER_OFF,
  no_speaker: 'This camera has no speaker Spywake can use',
  camera: 'The camera isn’t taking sound right now',
  unavailable: 'The server is busy. Try again in a moment',
} as const;
const ENDED = {
  stopped: null,
  longest: 'A talk lasts 60 seconds at most. Hold again to go on',
  silence: 'Nothing came from your microphone',
  camera: 'The camera stopped taking sound',
  forbidden: NO_RIGHT, off: SPEAKER_OFF,
} as const;
const HERE = {
  short: 'Hold the button for as long as you talk',
  left: 'Talking stopped when you left',
  lost: 'The connection to the server was lost',
  changed: 'Talking stopped when the microphone changed',
  none: 'No microphone was found',
  microphone: 'The microphone couldn’t be opened',
} as const;

const known = <T extends object>(words: T, reason: string): reason is Extract<keyof T, string> => Object.hasOwn(words, reason);

/** What is said of a talk that didn't begin. */
export function refusedWords(reason: string, name?: string | null): string {
  if (reason === 'busy') return name ? isTalking(name) : REFUSED.unavailable;
  return REFUSED[known(REFUSED, reason) ? reason : 'unavailable'];
}
/** What is said of one that is over, or null where nothing need be. */
export const endedWords = (reason: string): string | null => ENDED[known(ENDED, reason) ? reason : 'camera'];
export const hereWords = (why: keyof typeof HERE): string => HERE[why];

/** How to allow a microphone this browser has refused, by its name as `deviceName` has it. */
export function allowWords(browser: string, system = false): string {
  if (system) return 'Your device doesn’t let this browser use the microphone. Allow it in the device’s privacy settings';
  if (browser.startsWith('Firefox')) return 'To allow it, press the microphone sign beside the address';
  if (/^Safari on (iPhone|iPad)/.test(browser)) return 'To allow it, press the sign beside the address, then Website Settings';
  if (browser.startsWith('Safari')) return 'To allow it, open the Safari menu, then Settings for this website';
  return 'To allow it, press the sign at the start of the address';
}

// What shows ------------------------------------------------------------------------------------------------------------

export type TalkPhase = 'idle' | 'connecting' | 'talking';
/** `denied`: the microphone was refused, `words` how to allow it. */
export type TalkNote = { readonly why: string; readonly words: string };
export type TalkView = {
  /** The microphone button: orange with the bar open, grey while somebody else talks. */
  readonly mic: 'plain' | 'on' | 'grey';
  /** The big button; null with the bar shut. Grey it can't be held, but a refused microphone can be asked for again. */
  readonly bar: { readonly hold: string; readonly look: 'plain' | 'on' | 'grey'; readonly time: string | null; readonly under: string } | null;
  /** Who talks, on the picture. */
  readonly pill: string | null;
};

const LONGEST_S = 60, COUNTDOWN_S = 10;
/** How long a talk has gone on, and over its last seconds how much is left. */
export function talkTime(seconds: number, longestS = LONGEST_S): string {
  const left = longestS - seconds;
  if (left <= COUNTDOWN_S) return `${Math.max(0, Math.ceil(left))} s left`;
  return `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, '0')}`;
}

export function talkView({ open, phase, seconds = 0, longestS, other, note, heard }: {
  open: boolean; phase: TalkPhase; seconds?: number; longestS?: number; other: string | null; note: TalkNote | null; heard: boolean;
}): TalkView {
  const mic = other ? 'grey' : open ? 'on' : 'plain';
  if (!open) return { mic, bar: null, pill: other && isTalking(other) };
  const bar = (hold: string, look: 'plain' | 'on' | 'grey', under: string, time: string | null = null) => ({ mic, pill: null, bar: { hold, look, time, under } }) as const;
  if (other) return bar(isTalking(other), 'grey', `You can talk when ${other} is done`);
  if (phase === 'connecting') return bar('Connecting…', 'plain', 'Speak when it says Talking');
  if (phase === 'talking') return bar('Talking', 'on', heard ? 'The camera is muted for you while you talk' : 'People at the camera can hear you', talkTime(seconds, longestS));
  if (note?.why === 'denied') return bar('The microphone isn’t allowed', 'grey', note.words);
  return bar(HOLD, 'plain', note?.words ?? 'People at the camera hear a short tone first');
}

// One bar ---------------------------------------------------------------------------------------------------------------

/** A press let go sooner than this was a tap. */
export const SHORT_MS = 300;
/** The camera's sound comes back this long after a talk: the camera plays the last words a while later than they were said. */
export const SOUND_BACK_MS = 1_500;
/** How long after its end this device's own talk may still be in the mirror. */
const OWN_GONE_MS = 3_000;
/** Before the microphone gives anything, the server is sent silence this often: a second without a block ends the talk. */
const SILENCE_MS = 400;
/** How long the microphone may take to give its first block once the camera listens. A wireless one needs a second or two. */
const MICROPHONE_MS = 5_000;

/** How long the server may take to say that the camera listens. The line may be gone without a word. */
const READY_MS = 15_000;

/**
 * A click that no finger or mouse made: the keyboard's or a screen reader's, by somebody who can't hold. A pointer's own click
 * counts its presses, and may come long after it went up: it never starts a talk.
 */
export const unheldClick = ({ detail }: Pick<MouseEvent, 'detail'>) => detail === 0;

/** The socket, opened with the bar. What is sent before it is there waits for it. */
export type TalkWire = { send(message: string | ArrayBuffer): void; /** The line has stalled: what is said now would come too late. */ behind(): boolean; close(): void };
export type TalkState = {
  readonly phase: TalkPhase; readonly note: TalkNote | null;
  /** When the camera began to listen, on `now`'s clock, and how long it may last. */
  readonly sinceMs: number; readonly longestMs: number;
  /** A talk of this device's was a moment ago. */
  readonly fresh: boolean;
};

export class TalkBar {
  private state: TalkState = { phase: 'idle', note: null, sinceMs: 0, longestMs: LONGEST_S * 1_000, fresh: false };
  private wire: TalkWire | null = null;
  private microphone: Microphone | null = null;
  /** The number of the latest talk: greater than every one before. */
  private talk = 0;
  private tap = false;
  private pressedMs = 0;
  /** The camera listens. */
  private listening = false;
  /** This device's clock less the microphone's, in microseconds, from its first block of a talk. */
  private zeroUs: number | null = null;
  private timers: (() => void)[] = [];
  private fading: (() => void) | null = null;
  /** The mirror's entries by when they began: the one before this talk, and this talk's own. */
  private entry: number | null = null;
  private before: number | null = null;
  private own: number | null = null;

  constructor(private readonly make: {
    wire(on: { message(reply: TalkReply): void; closed(): void }): TalkWire;
    microphone(ear: MicrophoneEar): Microphone;
    /** Milliseconds on a clock that runs evenly. */
    now(): number;
    after(ms: number, run: () => void): () => void;
    changed(state: TalkState): void;
    loud(level: number): void;
    /** What is said of a refused microphone (`allowWords`). */
    allow(system: boolean): string;
  }) {}

  /** The bar is open: the socket with it, so that a press finds it there. */
  open() { this.wire ??= this.connect(); }

  private connect(): TalkWire {
    const wire = this.make.wire({
      message: (reply) => { if (this.wire === wire) this.heard(reply); },
      closed: () => { if (this.wire === wire) this.lost(); },
    });
    return wire;
  }

  /** The next press opens another connection. */
  private lost() {
    this.wire = null;
    this.end('lost', false);
  }

  private send(command: TalkCommand) { this.wire?.send(JSON.stringify(command)); }
  private set(change: Partial<TalkState>) { this.make.changed(this.state = { ...this.state, ...change }); }

  /** The button went down, with a finger or the mouse or H (`hold`), or was pressed by keyboard or screen reader. */
  press(how: 'hold' | 'press') {
    if (this.state.phase !== 'idle') return;
    this.open();
    this.talk++;
    this.tap = how === 'hold';
    this.pressedMs = this.make.now();
    this.listening = false;
    this.zeroUs = null;
    this.before = this.entry;
    this.own = null;
    this.fading?.();
    this.fading = null;
    this.set({ phase: 'connecting', note: null, fresh: false });
    // Both at once: the voice is there by the time the camera listens.
    this.send({ type: 'start', talk: this.talk });
    this.timers.push(this.make.after(READY_MS, () => {
      if (this.listening) return;
      const { wire } = this;
      this.lost();
      wire?.close();
    }));
    const talk = this.talk, here = () => talk === this.talk && this.state.phase !== 'idle';
    this.microphone = this.make.microphone({
      block: (block) => { if (here()) this.said(block); },
      gone: (why) => { if (here()) this.end(why); },
    });
  }

  letGo() {
    if (this.state.phase === 'idle') return;
    this.end(this.tap && this.make.now() - this.pressedMs < SHORT_MS ? 'short' : null);
  }

  /** Another app, tab or window. */
  left() { this.end('left'); }

  /** The bar is shut, or the camera left. */
  shut() {
    this.end(null);
    const { wire } = this;
    this.wire = null;
    wire?.close();
    if (this.state.note) this.set({ note: null });
  }

  dispose() {
    this.shut();
    this.fading?.();
  }

  /** What the browser said when it was asked as the bar opened, or null: it may be used now. */
  asked(why: MicrophoneFault | null) {
    if (this.state.phase !== 'idle') return;
    if (why) this.set({ note: this.noteOf(why) });
    else if (this.state.note?.why === 'denied') this.set({ note: null });
  }

  /** Who else is talking, by the mirror's entry for the camera: this device's own talk is in it too. */
  other(entry: Talking | null | undefined): string | null {
    this.entry = entry?.since_us ?? null;
    if (!entry || entry.since_us === this.own) return null;
    if (this.state.phase !== 'idle') {
      if (entry.since_us !== this.before) this.own = entry.since_us;
      return null;
    }
    return this.state.fresh && this.own === null && entry.since_us !== this.before ? null : entry.name;
  }

  private noteOf(why: keyof typeof HERE | 'denied' | 'system'): TalkNote {
    return why === 'denied' || why === 'system' ? { why: 'denied', words: this.make.allow(why === 'system') } : { why, words: HERE[why] };
  }

  private end(why: keyof typeof HERE | 'denied' | 'system' | TalkNote | null, tell = true) {
    if (this.state.phase === 'idle') return;
    this.microphone?.stop();
    this.microphone = null;
    for (const cancel of this.timers.splice(0)) cancel();
    if (tell) this.send({ type: 'stop', talk: this.talk });
    this.make.loud(0);
    this.fading = this.make.after(OWN_GONE_MS, () => { this.fading = null; this.set({ fresh: false }); });
    this.set({ phase: 'idle', note: typeof why === 'string' ? this.noteOf(why) : why, fresh: true });
  }

  private heard(reply: TalkReply) {
    // An answer to a talk that is over here already.
    if (reply.talk !== this.talk || this.state.phase === 'idle') return;
    if (reply.type === 'refused') {
      this.end({ why: reply.reason, words: refusedWords(reply.reason, reply.name) }, false);
      // Nothing of this device's is in the mirror.
      this.own = null;
      this.set({ fresh: false });
      return;
    }
    if (reply.type === 'ended') {
      const words = endedWords(reply.reason);
      this.end(words === null ? null : { why: reply.reason, words }, false);
      return;
    }
    this.listening = true;
    const longestMs = reply.longest_us / 1_000;
    this.timers.push(this.make.after(longestMs, () => this.end({ why: 'longest', words: ENDED.longest })));
    if (this.zeroUs === null) {
      this.wait();
      this.timers.push(this.make.after(MICROPHONE_MS, () => { if (this.zeroUs === null) this.end('microphone'); }));
    }
    this.set({ sinceMs: this.make.now(), longestMs, phase: this.zeroUs === null ? 'connecting' : 'talking' });
  }

  /** Keeps the talk while the microphone is still being opened. */
  private wait() {
    if (this.zeroUs !== null) return;
    this.wire?.send(talkMessage(this.make.now() * 1_000, new Int16Array(TALK_BLOCK)));
    this.timers.push(this.make.after(SILENCE_MS, () => this.wait()));
  }

  private said({ atUs, samples, loud }: TalkBlock) {
    this.zeroUs ??= this.make.now() * 1_000 - atUs;
    if (!this.listening) return;
    if (this.state.phase === 'connecting') this.set({ phase: 'talking' });
    this.make.loud(loud);
    if (this.wire && !this.wire.behind()) this.wire.send(talkMessage(this.zeroUs + atUs, samples));
  }
}

/** How much may wait in the browser for the line: 0.3 s of blocks. What is older the server throws away. */
const BEHIND = 15 * (8 + 2 * TALK_BLOCK);

/** `socket` as a bar's wire. What is said before it is open waits for it. */
export function talkWire(socket: WebSocket, on: { message(reply: TalkReply): void; closed(): void }): TalkWire {
  const waiting: (string | ArrayBuffer)[] = [];
  socket.binaryType = 'arraybuffer';
  socket.onopen = () => { for (const message of waiting.splice(0)) socket.send(message); };
  socket.onmessage = ({ data }) => {
    try {
      on.message(JSON.parse(data as string) as TalkReply);
    } catch { /* A newer server's word for something this client doesn't know. */ }
  };
  socket.onclose = () => on.closed();
  return {
    send: (message) => { if (socket.readyState === WebSocket.CONNECTING) waiting.push(message); else if (socket.readyState === WebSocket.OPEN) socket.send(message); },
    behind: () => socket.bufferedAmount > BEHIND,
    close: () => { socket.onclose = null; socket.close(1000); },
  };
}
