// The page's audio worklet: it asks `SoundPlayer` for the next samples, and `SoundTiming` for the time they are of. The
// media worker sends it the sound itself (`SoundFeed`), past the page, so a busy page never makes a gap; the page only
// says when what is rendered reaches the ear.
import { SoundPlayer, SoundTiming, type SoundPcm } from './sound-player';

declare const sampleRate: number;
declare const currentFrame: number;
declare class AudioWorkletProcessor { readonly port: MessagePort }
declare function registerProcessor(name: string, processor: new () => AudioWorkletProcessor): void;

/**
 * From the media worker. `lagUs`: the server time of the picture on screen less the time now; null while a recording stands
 * still. `recorded`: the picture is a recording's (`SoundTiming.recorded`).
 */
export type SoundFeedMessage = { type: 'pcm'; pcm: SoundPcm } | { type: 'lag'; lagUs: number | null; recorded: boolean } | { type: 'clear' };
/** From the page. `zeroUs`: when the first sample of the context was heard. */
export type SoundPageMessage = { type: 'feed'; port: MessagePort } | { type: 'zero'; zeroUs: number } | { type: 'probe' };
/** To the page, in the test build. */
export type SoundProbe = { jumps: number; silent: number; offUs: number; behindUs: number; /** When a loud sound began after a quiet, in the context's seconds: the latest few. */ onsets: number[] };

registerProcessor('sw-sound', class extends AudioWorkletProcessor {
  private readonly player = new SoundPlayer(sampleRate);
  private readonly timing = new SoundTiming();
  private zeroUs: number | null = null;
  private readonly onsets: number[] = [];
  private quiet = Infinity;
  /** The view that is heard. What one before it still sends is no longer played. */
  private feed: MessagePort | null = null;

  constructor() {
    super();
    this.port.onmessage = ({ data }: MessageEvent<SoundPageMessage>) => {
      if (data.type === 'zero') this.zeroUs = data.zeroUs;
      else if (data.type === 'feed') {
        const { port } = data;
        this.feed = port;
        this.clear();
        this.timing.picture = null;
        port.onmessage = ({ data: message }: MessageEvent<SoundFeedMessage>) => { if (this.feed === port) this.fed(message); };
      }
      else if (__SW_TEST_HOOKS__) {
        const { jumps, silent, offUs } = this.player;
        this.port.postMessage({ jumps, silent, offUs, behindUs: (this.timing.picture ?? 0) - (this.timing.lag() ?? 0), onsets: this.onsets } satisfies SoundProbe);
      }
    };
  }

  private listenForTests(samples: Float32Array) {
    samples.forEach((value, index) => {
      if (Math.abs(value) < 0.1) { this.quiet++; return; }
      if (this.quiet > sampleRate * 0.3) this.onsets.push((currentFrame + index) / sampleRate);
      if (this.onsets.length > 100) this.onsets.shift();
      this.quiet = 0;
    });
  }

  private get heardUs() { return this.zeroUs === null ? null : this.zeroUs + (currentFrame * 1e6) / sampleRate; }

  private clear() {
    this.player.clear();
    this.timing.restart();
  }

  private fed(message: SoundFeedMessage) {
    if (message.type === 'lag') {
      this.timing.picture = message.lagUs;
      this.timing.recorded = message.recorded;
    } else if (message.type === 'clear') this.clear();
    else {
      if (!message.pcm.follows) this.timing.restart();
      if (this.heardUs !== null) this.timing.arrived(message.pcm.startUs, this.heardUs);
      this.player.push(message.pcm);
    }
  }

  process(_inputs: Float32Array[][], [output]: Float32Array[][]) {
    const lag = this.timing.lag();
    if (this.heardUs === null || (lag === null && !this.player.sounding)) return true;
    this.player.render(output[0], lag === null ? null : this.heardUs + lag);
    if (__SW_TEST_HOOKS__) this.listenForTests(output[0]);
    for (let channel = 1; channel < output.length; channel++) output[channel].set(output[0]);
    return true;
  }
});
