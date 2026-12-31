// The person's own microphone, for as long as a talk button is held. It is opened on the press and its
// tracks are stopped on release, so the browser's own mark goes out with it.
import type { TalkBlock } from './talk-blocks';
import workletUrl from './talk-worklet.ts?worker&url';

/** `denied` by the person or the browser, `system`: by the computer; `none` there; `microphone`: it couldn't be opened; `changed`: taken away meanwhile. */
export type MicrophoneFault = 'denied' | 'system' | 'none' | 'microphone' | 'changed' | 'left';
export type Microphone = { stop(): void };
export type MicrophoneEar = { block(block: TalkBlock): void; gone(why: MicrophoneFault): void };

/**
 * The camera's sound may still be in the room as the button goes down, hence the echo cancelling. How loud the voice is stays
 * as it is: the server evens it out, for every client alike.
 */
const WANTED: MediaStreamConstraints = { audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: false, channelCount: 1 } };

function faultOf(error: unknown): MicrophoneFault {
  const { name = '', message = '' } = error instanceof Error ? error : {};
  if (name === 'NotAllowedError' || name === 'SecurityError') return /system/i.test(message) ? 'system' : 'denied';
  return name === 'NotFoundError' ? 'none' : 'microphone';
}

const release = (stream: MediaStream) => { for (const track of stream.getTracks()) track.stop(); };

/** Opens the microphone, within the press. After `stop` nothing more is told. */
export function openMicrophone(ear: MicrophoneEar): Microphone {
  let stopped = false, stream: MediaStream | null = null, context: AudioContext | null = null;
  // Held here: Firefox and Safari may otherwise clear them away in the middle of a talk.
  let nodes: AudioNode[] = [];
  const stop = () => {
    if (stopped) return;
    stopped = true;
    if (stream) release(stream);
    for (const node of nodes) node.disconnect();
    nodes = [];
    if (!context) return;
    context.onstatechange = null;
    void context.close().catch(() => {});
  };
  const gone = (why: MicrophoneFault) => {
    if (stopped) return;
    stop();
    ear.gone(why);
  };
  const open = async () => {
    const made = context = new AudioContext({ latencyHint: 'interactive' });
    const [given] = await Promise.all([
      navigator.mediaDevices.getUserMedia(WANTED).then((given) => {
        // Let go while the browser still asked, or opened it.
        if (stopped) release(given);
        return (stream = given);
      }),
      made.audioWorklet.addModule(workletUrl),
    ]);
    if (stopped) return;
    // Only now: a finger going down isn't yet a press to an iPhone, which starts no sound for it unless the page has the microphone.
    await made.resume();
    if (stopped) return;
    given.getAudioTracks()[0].onended = () => gone('changed');
    // A call or Siri on an iPhone.
    made.onstatechange = () => { if (made.state !== 'running') gone('left'); };
    const source = made.createMediaStreamSource(given), node = new AudioWorkletNode(made, 'sw-talk', { outputChannelCount: [1], channelCount: 1, channelCountMode: 'explicit' });
    node.port.onmessage = ({ data }: MessageEvent<TalkBlock>) => { if (!stopped) ear.block(data); };
    nodes = [source, node];
    source.connect(node).connect(made.destination);
  };
  open().catch((error) => gone(faultOf(error)));
  return { stop };
}

async function permission(): Promise<PermissionStatus | null> {
  try {
    return await navigator.permissions.query({ name: 'microphone' as PermissionName });
  } catch {
    return null;
  }
}

let allowedOnce = false;
/**
 * Has the browser ask for the microphone as the bar opens, where it would ask: during a hold its question would end the hold.
 * The one time the microphone is opened without a hold, and closed again at once. Null once it may be used.
 */
export async function askForMicrophone(): Promise<MicrophoneFault | null> {
  const { state } = await permission() ?? {};
  if (state === 'denied') return 'denied';
  if (state === 'granted' || allowedOnce) return null;
  try {
    release(await navigator.mediaDevices.getUserMedia(WANTED));
    allowedOnce = true;
    return null;
  } catch (error) {
    return faultOf(error);
  }
}

/** Tells when the person has changed their mind in the browser's own settings. */
export function followPermission(allowed: () => void): () => void {
  const here = new AbortController();
  void permission().then((status) => status?.addEventListener('change', () => { if (status.state !== 'denied') allowed(); }, { signal: here.signal }));
  return () => here.abort();
}
