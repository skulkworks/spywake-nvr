// Hearing a camera, the page's half: one player for the whole window, made on the press that
// turns the sound on (a browser plays nothing before one) and taken down when it goes off, so a silent page has none.
// The sound itself goes from the media worker to the audio worklet past the page (`sound-feed.ts`, `sound-worklet.ts`);
// the page only says when what is rendered reaches the ear, how loud it is, and who is heard: one camera at a time.
import { testHook } from '../../test-hooks';
import type { SoundFault } from './sound-feed';
import type { SoundPageMessage } from './sound-worklet';
import workletUrl from './sound-worklet.ts?worker&url';

/** Where a camera's sound goes. A view that is opened again asks for another `port`. */
export type Ear = { port(): MessagePort; readonly baseUs: number; fault(fault: SoundFault | { code: string }): void };
/** A view with a camera to hear (`CameraPicture`). */
export type Heard = { listen(ear: Ear | null): void };
/** Why it ended without being turned off: another camera is heard, the system took the speaker, or it can't be heard. */
export type SoundEnded = 'other' | 'interrupted' | { fault: SoundFault | { code: string } };

/**
 * One camera as it is heard: from whichever of its pictures is on the screen, live or recorded. Going from one to the other
 * keeps the speaker; what is no longer on the screen is silent at once.
 */
export class HeardCamera implements Heard {
  private ear: Ear | null = null;
  private source: Heard | null = null;

  listen(ear: Ear | null) {
    this.ear = ear;
    this.source?.listen(ear);
  }

  /** What is on the screen now, or null for nothing that may be heard. */
  from(source: Heard | null) {
    if (source === this.source) return;
    this.source?.listen(null);
    this.source = source;
    if (this.ear) source?.listen(this.ear);
  }
}

/** How often the page looks when what is rendered is heard, and over how many looks. */
const LOOK_MS = 100;
const LOOKS = 25;
const FADE_S = 0.01;

/** The parts of the browser it plays through, for the tests. */
export type SoundOutput = Pick<AudioContext, 'state' | 'currentTime' | 'getOutputTimestamp' | 'resume' | 'close' | 'destination' | 'audioWorklet' | 'createGain'> & {
  onstatechange: AudioContext['onstatechange'];
};
type Make = { context(): SoundOutput; node(context: SoundOutput): AudioWorkletNode };
const browser: Make = {
  context: () => new AudioContext({ latencyHint: 'interactive' }),
  node: (context) => new AudioWorkletNode(context as AudioContext, 'sw-sound', { numberOfInputs: 0, outputChannelCount: [1] }),
};

/** Safari's word for what kind of sound a page makes: as playback, an iPhone's silent switch doesn't stop it, but no microphone opens. */
function audioSession(type: 'playback' | 'play-and-record' | 'auto') {
  const session = (navigator as Navigator & { audioSession?: { type: string } }).audioSession;
  if (session) session.type = type;
}

type Player = { context: SoundOutput; gain: GainNode; view: Heard; ended: (why: SoundEnded) => void; timer?: ReturnType<typeof setInterval>; unhook?: () => void };

export class Hearing {
  private player: Player | null = null;
  private loud = 1;
  private hushed = false;
  private capturing = false;

  constructor(private readonly make: Make = browser) {}

  /** The view heard now, or null. */
  get view(): Heard | null { return this.player?.view ?? null; }

  /** From 0 to 1, as the slider has it. An ear takes half as loud for less than half: hence the square. */
  volume(value: number) {
    this.loud = value * value;
    const { player } = this;
    if (player) player.gain.gain.setTargetAtTime(this.level, player.context.currentTime, FADE_S);
  }

  private get level() { return this.hushed ? 0 : this.loud; }

  /** Muted on this device while the person talks through a camera: the sound goes on, unheard. */
  hush(on: boolean) {
    this.hushed = on;
    const { player } = this;
    if (player) player.gain.gain.setTargetAtTime(this.level, player.context.currentTime, FADE_S);
  }

  /** The person's microphone is about to be opened, or is closed again. */
  capture(on: boolean) {
    this.capturing = on;
    this.session();
  }

  private session() { audioSession(this.capturing ? 'play-and-record' : this.player ? 'playback' : 'auto'); }

  /** Hear `view`, on a person's press. `ended` is told when it ends by itself, never after `stop`. */
  async start(view: Heard, ended: (why: SoundEnded) => void) {
    this.end('other');
    const context = this.make.context();
    const gain = context.createGain();
    gain.gain.value = this.level;
    gain.connect(context.destination);
    const player: Player = { context, gain, view, ended };
    this.player = player;
    this.session();
    try {
      // Asked for within the press; it may answer only once the speaker is there.
      const running = context.resume();
      await context.audioWorklet.addModule(workletUrl);
      await running;
    } catch {
      if (this.player === player) this.end({ fault: 'no-decoder' });
      return;
    }
    if (this.player !== player) return;
    const node = this.make.node(context);
    node.connect(gain);
    const tell = (message: SoundPageMessage, transfers: Transferable[] = []) => node.port.postMessage(message, transfers);
    // Times are told from here on: microseconds since 1970 are too coarse to add up sample by sample.
    const baseUs = Math.floor(performance.timeOrigin + performance.now()) * 1000;
    const zeros: number[] = [];
    const look = () => {
      const { contextTime, performanceTime } = context.getOutputTimestamp();
      if (!performanceTime || contextTime === undefined) return;
      zeros.push((performance.timeOrigin + performanceTime) * 1000 - baseUs - contextTime * 1e6);
      if (zeros.length > LOOKS) zeros.shift();
      tell({ type: 'zero', zeroUs: [...zeros].sort((a, b) => a - b)[zeros.length >> 1] });
    };
    player.timer = setInterval(look, LOOK_MS);
    look();
    // A call, Siri or headphones going: it never comes back by itself, nor on another speaker.
    context.onstatechange = () => { if (this.player === player && context.state !== 'running') this.end('interrupted'); };
    if (__SW_TEST_HOOKS__) player.unhook = testHook('swHearing', { context, gain, node });
    view.listen({
      baseUs,
      port: () => {
        const { port1, port2 } = new MessageChannel();
        tell({ type: 'feed', port: port2 }, [port2]);
        return port1;
      },
      fault: (fault) => { if (this.player === player) this.end({ fault }); },
    });
  }

  /** `view` is no longer heard: with a short fade, and the speaker given back. */
  stop(view: Heard) { if (this.player?.view === view) this.end(null); }

  private end(why: SoundEnded | null) {
    const { player } = this;
    if (!player) return;
    this.player = null;
    const { context, gain } = player;
    context.onstatechange = null;
    clearInterval(player.timer);
    player.unhook?.();
    player.view.listen(null);
    gain.gain.setTargetAtTime(0, context.currentTime, FADE_S / 3);
    setTimeout(() => {
      void context.close().catch(() => {});
      if (!this.player) this.session();
    }, 50);
    if (why) player.ended(why);
  }
}

/** The page's one. */
export const hearing = new Hearing();
