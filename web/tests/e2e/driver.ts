import { ArchiveEngine } from '../../src/lib/sw/archive-engine';
import { Control } from '../../src/lib/sw/control';
import { MediaSession, MediaSocket } from '../../src/lib/sw/media';
import type { Lane, MediaCommand, MediaReply, Playback, Range } from '../../src/lib/sw/api';
import { decodeRecord } from '../../src/lib/sw/wire';

type Event = { at: number; initial?: Lane[]; command?: MediaCommand; reply?: MediaReply;
  timing?: { lane: number; epoch: number; periodUs: number; delayUs: number };
  tracks?: { lane: number; epoch: number; sampleUs: number; count: number; ops: string[] };
  picture?: { lane: number; sequence: number; ptsUs: number; epoch: number }; disconnected?: string };
const events: Event[] = [];
const presented: { id: number; at: number; sequence: number; ptsUs: number }[] = [];

class ObservedControl extends Control {
  override media(...args: Parameters<Control['media']>) {
    events.push({ at: performance.now(), initial: args[1].lanes });
    const socket = super.media(...args);
    const send = socket.send.bind(socket);
    socket.send = (payload) => {
      if (typeof payload === 'string') events.push({ at: performance.now(), command: JSON.parse(payload) });
      send(payload);
    };
    socket.addEventListener('message', ({ data }) => {
      const at = performance.now();
      if (typeof data === 'string') events.push({ at, reply: JSON.parse(data) });
      else if (data instanceof ArrayBuffer) {
        const { lane, epoch, payload } = decodeRecord(data);
        if (payload.kind === 'timing') events.push({ at, timing: { lane, epoch, periodUs: payload.periodUs, delayUs: payload.delayUs } });
        else if (payload.kind === 'tracks') events.push({ at, tracks: { lane, epoch, sampleUs: payload.sampleUs, count: payload.entries.length, ops: payload.entries.map((entry) => entry.op) } });
        else if (payload.kind === 'picture') events.push({ at, picture: { lane, epoch, sequence: payload.sequence, ptsUs: payload.ptsUs } });
      }
    });
    return socket;
  }
}

const control = new ObservedControl();
const session = new MediaSession(control);
const views: ArchiveEngine[] = [];
let raw: MediaSocket | undefined;

export const driver = {
  async archive(camera: string, range: Range, coverage: Range[]) {
    const info = await control.info();
    if (!info.ok) throw new Error('Could not read recorder limits.');
    const element = document.createElement('canvas');
    element.width = 640;
    element.height = 360;
    document.body.append(element);
    const canvas = element.transferControlToOffscreen();
    const context = canvas.getContext('2d', { alpha: false })!;
    const id = views.length;
    const draw = context.drawImage.bind(context);
    context.drawImage = (image, ...coordinates: number[]) => {
      Reflect.apply(draw, context, [image, ...coordinates]);
      const at = performance.now();
      queueMicrotask(() => {
        const frame = views[id].status.displayed;
        if (frame) presented.push({ id, at, ...frame });
      });
    };
    views.push(new ArchiveEngine(info.value, camera, 'sub', range, ['avc'], canvas, 15, coverage, session));
    return info.value.limits.playback_max_duration_us;
  },
  seek(at: number, id = 0) { views[id].seek(at); },
  scrub(at: number, id = 0) { views[id].scrub(at); },
  play(rate: number, id = 0) { views[id].play(rate); },
  pause(id = 0) { views[id].pause(); },
  status(id = 0) { return views[id].status; },
  openRaw(lanes: Lane[]) {
    raw = new MediaSocket(control, 'archive', lanes, {
      reply: () => {}, record: () => {}, disconnected: (detail) => { events.push({ at: performance.now(), disconnected: detail }); },
    }, crypto.randomUUID());
  },
  subscribe(lanes: Lane[]) { return raw?.subscribe(lanes); },
  playback(lane: number, action: Playback) { return raw?.playback(lane, action); },
  events() { return events; },
  presented() { return presented; },
};

declare global { interface Window { fixturePlayback: typeof driver } }
window.fixturePlayback = driver;
