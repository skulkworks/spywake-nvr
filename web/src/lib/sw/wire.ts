import type { Codec, Lane } from './api';

export const MAX_BODY = 16 * 1024 * 1024;
export const MAX_RECORD = MAX_BODY + 4;
const MAX_CONFIG = 64 * 1024;
const MAX_TRACKS = 256;
const MAX_SOUND = 64 * 1024;
const MAX_SOUND_US = 10_000_000;
const HEADER = 12;

export type Timing = { kind: 'timing'; periodUs: number; delayUs: number };
export type Picture = {
  kind: 'picture';
  sequence: number;
  ptsUs: number;
  dtsUs: number;
  arrivalUs: number;
  captureUs: number | null;
  ageUs: number;
  key: boolean;
  reset: boolean;
  still: boolean;
  liveEdge: boolean;
  codec: Codec;
  width: number;
  height: number;
  config: Uint8Array<ArrayBuffer>;
  data: Uint8Array<ArrayBuffer>;
};
export type Box = { classCode: number; confidence: number; x: number; y: number; width: number; height: number };
export type TrackOp =
  | { op: 'measured' | 'predicted' | 'tentative'; id: string; box: Box }
  | { op: 'end'; id: string }
  | { op: 'handover'; id: string; next: string }
  /** Operation 6: the track was not moving at its sample just before in this record (a recorded lane that asked). */
  | { op: 'still'; id: string };
export type Tracks = { kind: 'tracks'; sampleUs: number; entries: TrackOp[] };
export type SoundCodec = 'aac' | 'ulaw' | 'alaw' | 'opus';
/** One block of sound as the camera sent it, on a lane that asked for it. `reset`: start afresh, with the decoder's settings in `config`. */
export type SoundBlock = {
  kind: 'sound'; end: false; sequence: number; ptsUs: number; durationUs: number; reset: boolean;
  codec: SoundCodec; channels: number; rate: number; config: Uint8Array<ArrayBuffer>; data: Uint8Array<ArrayBuffer>;
};
/** No sound from here on, until a block that starts afresh. */
export type SoundEnd = { kind: 'sound'; end: true; sequence: number; ptsUs: number };
export type WireRecord = { lane: number; epoch: number; payload: Timing | Picture | Tracks | SoundBlock | SoundEnd };

export class WireError extends Error {}

function requireWire(valid: unknown, message: string): asserts valid {
  if (!valid) throw new WireError(message);
}

function exact(n: bigint) {
  const number = Number(n);
  requireWire(Number.isSafeInteger(number), 'Integer exceeds the wire domain.');
  return number;
}

function bodyLength(view: DataView) {
  const body = view.getUint32(0);
  requireWire(body >= 8 && body <= MAX_BODY, 'Invalid record length.');
  return body;
}

function header(view: DataView, body: number) {
  requireWire(view.getUint8(4) === 0, 'Unsupported binary version.');
  const kind = view.getUint8(5);
  const lane = view.getUint16(6);
  const epoch = view.getUint32(8);
  requireWire(lane && epoch, 'Lane and epoch must be nonzero.');
  requireWire(kind >= 1 && kind <= 4, 'Unsupported record kind.');
  requireWire(kind === 1 ? body === 16 : kind === 2 ? body > 66 : kind === 4 ? body >= 40 && body <= 40 + MAX_CONFIG + MAX_SOUND : body >= 35 && body <= 18 + MAX_TRACKS * 33,
    'Invalid length for this record kind.');
  return { kind, lane, epoch };
}

function picture(view: DataView, bytes: Uint8Array<ArrayBuffer>): Picture {
  const sequence = exact(view.getBigUint64(12));
  const ptsUs = exact(view.getBigInt64(20));
  const dtsUs = exact(view.getBigInt64(28));
  const arrivalUs = exact(view.getBigInt64(36));
  const capture = exact(view.getBigInt64(44));
  const ageUs = exact(view.getBigUint64(52));
  const flags = view.getUint8(60);
  const code = view.getUint8(61);
  const width = view.getUint16(62);
  const height = view.getUint16(64);
  const configLength = view.getUint32(66);
  const key = !!(flags & 1);
  const reset = !!(flags & 2);
  const still = !!(flags & 4);
  const liveEdge = !!(flags & 8);
  const captureUs = flags & 16 ? capture : null;
  requireWire(code === 1 || code === 2, 'Unsupported codec.');
  requireWire(configLength <= MAX_CONFIG && 70 + configLength < bytes.length, 'Invalid picture payload length.');
  requireWire(!(flags & ~31) && (captureUs !== null || capture === 0) && width && height &&
    (key || configLength === 0) && (!(reset || still) || (key && configLength)) && !(still && liveEdge),
  'Invalid picture flags or dimensions.');
  return {
    kind: 'picture', sequence, ptsUs, dtsUs, arrivalUs, captureUs, ageUs, key, reset, still, liveEdge,
    codec: code === 1 ? 'avc' : 'hevc', width, height,
    config: bytes.subarray(70, 70 + configLength), data: bytes.subarray(70 + configLength),
  };
}

function uuid(bytes: Uint8Array<ArrayBuffer>, start: number) {
  const hex = Array.from(bytes.subarray(start, start + 16), (byte) => byte.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

function tracks(view: DataView, bytes: Uint8Array<ArrayBuffer>): Tracks {
  const sampleUs = exact(view.getBigInt64(12));
  const count = view.getUint16(20);
  let index = 22;
  requireWire(count > 0 && count <= MAX_TRACKS && index + count * 17 <= bytes.length, 'Invalid track count.');
  const entries: TrackOp[] = [];
  for (let i = 0; i < count; i++) {
    requireWire(index + 17 <= bytes.length, 'Truncated track.');
    const op = view.getUint8(index);
    const id = uuid(bytes, index + 1);
    index += 17;
    if (op === 3) entries.push({ op: 'end', id });
    else if (op === 6) entries.push({ op: 'still', id });
    else if (op === 4) {
      requireWire(index + 16 <= bytes.length, 'Truncated handover.');
      const next = uuid(bytes, index);
      requireWire(next !== id, 'Track hands over to itself.');
      index += 16;
      entries.push({ op: 'handover', id, next });
    } else {
      requireWire(op === 1 || op === 2 || op === 5, 'Unsupported track operation.');
      requireWire(index + 12 <= bytes.length, 'Truncated box.');
      const classCode = view.getUint16(index);
      const confidence = view.getUint16(index + 2);
      const x = view.getUint16(index + 4);
      const y = view.getUint16(index + 6);
      const width = view.getUint16(index + 8);
      const height = view.getUint16(index + 10);
      index += 12;
      requireWire(width && height && x + width <= 65535 && y + height <= 65535, 'Invalid box bounds.');
      entries.push({ op: op === 1 ? 'measured' : op === 2 ? 'predicted' : 'tentative', id,
        box: { classCode, confidence: confidence / 65535, x: x / 65535, y: y / 65535, width: width / 65535, height: height / 65535 } });
    }
  }
  requireWire(index === bytes.length, 'Trailing track bytes.');
  return { kind: 'tracks', sampleUs, entries };
}

const SOUND_CODECS: readonly (SoundCodec | undefined)[] = [undefined, 'aac', 'ulaw', 'alaw', 'opus'];

function sound(view: DataView, bytes: Uint8Array<ArrayBuffer>): SoundBlock | SoundEnd {
  const sequence = exact(view.getBigUint64(12));
  const ptsUs = exact(view.getBigInt64(20));
  const durationUs = view.getUint32(28);
  const flags = view.getUint8(32);
  const code = view.getUint8(33);
  const channels = view.getUint8(34);
  const rate = view.getUint32(36);
  const configLength = view.getUint32(40);
  requireWire(flags <= 2 && view.getUint8(35) === 0, 'Invalid sound flags.');
  if (flags === 2) {
    requireWire(bytes.length === 44 && !durationUs && !code && !channels && !rate && !configLength, 'An end of sound carries nothing.');
    return { kind: 'sound', end: true, sequence, ptsUs };
  }
  const codec = SOUND_CODECS[code];
  requireWire(codec, 'Unsupported sound codec.');
  requireWire(configLength <= MAX_CONFIG && 44 + configLength < bytes.length && bytes.length - 44 - configLength <= MAX_SOUND, 'Invalid sound payload length.');
  const reset = flags === 1;
  requireWire(durationUs >= 1 && durationUs <= MAX_SOUND_US && (channels === 1 || channels === 2) && rate >= 8_000 && rate <= 96_000 &&
    (configLength > 0) === (reset && codec === 'aac'), 'Invalid sound format.');
  return { kind: 'sound', end: false, sequence, ptsUs, durationUs, reset, codec, channels, rate,
    config: bytes.subarray(44, 44 + configLength), data: bytes.subarray(44 + configLength) };
}

/** Decode one WebSocket message. Config and sample views retain its backing buffer. */
export function decodeRecord(input: ArrayBuffer | Uint8Array<ArrayBuffer>): WireRecord {
  const bytes = input instanceof ArrayBuffer ? new Uint8Array(input) : input;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  requireWire(bytes.length >= HEADER, 'Truncated record header.');
  const body = bodyLength(view);
  requireWire(bytes.length === body + 4, 'Truncated or trailing record bytes.');
  const { kind, lane, epoch } = header(view, body);
  if (kind === 2) return { lane, epoch, payload: picture(view, bytes) };
  if (kind === 3) return { lane, epoch, payload: tracks(view, bytes) };
  if (kind === 4) return { lane, epoch, payload: sound(view, bytes) };
  const periodUs = view.getUint32(12);
  const delayUs = view.getUint32(16);
  requireWire(periodUs || !delayUs, 'Analysis delay needs a detector period.');
  return { lane, epoch, payload: { kind: 'timing', periodUs, delayUs } };
}

export function checkLane(record: WireRecord, lane: Lane) {
  const payload = record.payload;
  if (payload.kind === 'sound') requireWire(lane.sound, 'Sound on a lane that did not ask for it.');
  if (payload.kind === 'picture') {
    requireWire(lane.codecs.includes(payload.codec) && (lane.allow_reorder || payload.ptsUs === payload.dtsUs),
      'Picture uses unnegotiated features.');
  }
  if (payload.kind === 'tracks') {
    requireWire(lane.tracks && payload.entries.every(({ op }) => op === 'tentative' ? lane.tentative : op === 'still' ? lane.still : true),
      'Track operation was not negotiated.');
    // Operation 6 comes right after a measured sample of its own track in the same record.
    requireWire(payload.entries.every((entry, i) => entry.op !== 'still'
      || (payload.entries[i - 1]?.op === 'measured' && payload.entries[i - 1].id === entry.id)),
    'Operation 6 does not follow its sample.');
  }
}
