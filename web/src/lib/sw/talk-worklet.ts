// The page's audio worklet for talking: the microphone's samples as blocks for the socket (`talk-blocks.ts`). It plays nothing:
// its output stays silent.
import { TalkBlocks, type TalkBlock } from './talk-blocks';

declare const sampleRate: number;
declare const currentFrame: number;
declare class AudioWorkletProcessor { readonly port: MessagePort }
declare function registerProcessor(name: string, processor: new () => AudioWorkletProcessor): void;

registerProcessor('sw-talk', class extends AudioWorkletProcessor {
  private readonly blocks = new TalkBlocks(sampleRate);

  process([input]: Float32Array[][]) {
    // Without a channel the microphone gives nothing yet, or any more.
    if (input.length > 0) {
      for (const block of this.blocks.push(input[0], currentFrame)) this.port.postMessage(block satisfies TalkBlock, [block.samples.buffer]);
    }
    return true;
  }
});
