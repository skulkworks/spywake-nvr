import type { Lane, MediaCommand, MediaPurpose, MediaReply, Playback } from './api';
import { ClockEstimate, LiveClock, monotonicUs } from './clock';
import type { Control } from './control';
import { valid } from './media-schema';
import { Backoff, MEDIA_LOST, MEDIA_TIMED_OUT } from './retry';
import { LiveSpread } from './live-spread';
import { LinePressure } from './stream-choice';
import { SLOT_CHANNEL, type SlotNotice } from './media-protocol';
import { checkLane, decodeRecord } from './wire';
import type { WireRecord } from './wire';

/**
 * The close code and reason a server gives a media upgrade past the credential's cap of instances (api.md, Media
 * session): the browser cannot read the status of a refused upgrade, so the server opens the socket and closes it so.
 */
export const CAP_CLOSE_CODE = 4429;
/**
 * A hidden tab gives its window's media slot back after this long ("Too many windows"): its
 * connections close, live and recorded alike, so a window waiting for a slot can take over, and it
 * connects again when the tab shows.
 */
export const HIDDEN_RELEASE_MS = 20_000;
/** How long a window waiting for a slot waits before it asks again when it hears of none freed, spread by a fifth. */
export const SLOT_RETRY_MS = 15_000;
/** After hearing a slot freed, a waiting window asks within this long (spread, so waiting windows do not ask together). */
export const SLOT_FREED_DELAY_MS: readonly [number, number] = [300, 900];

type Listener = {
  open?: () => void;
  realign?: () => void;
  /** `lanes`, with Rejected for a set change: how many lanes the refused set held, across every view. */
  reply: (reply: MediaReply, receivedUs: number, lanes?: number) => void;
  record: (record: WireRecord, parseMs: number) => void;
  disconnected: (detail: string, lostAt?: number) => void;
  /** What a live lane is expected to send, in bits a second, where the server has measured it: its connection is chosen by it. */
  expected?: (lane: Lane) => number | null | undefined;
  /** The server refused the sound this view asked for (`MediaChannel.listen`), with its code: it isn't asked for again. */
  refusedSound?: (code: string) => void;
};

/** Orders lane changes with the server's omission acknowledgement. */
export class LaneTable {
  private lanes = new Map<number, { lane: Lane; retired: boolean }>();

  accept(lanes: Lane[]) {
    const wanted = new Set(lanes.map((lane) => lane.lane));
    for (const number of this.lanes.keys()) if (!wanted.has(number)) this.lanes.delete(number);
    for (const lane of lanes) {
      const binding = this.lanes.get(lane.lane);
      if (!binding) this.lanes.set(lane.lane, { lane, retired: false });
      // Its sound is the one thing that changes on a lane that stays. Blocks sent before it was turned off may still come.
      else if (lane.sound) binding.lane = { ...binding.lane, sound: true };
    }
  }

  retire(number: number) {
    const binding = this.lanes.get(number);
    if (binding) binding.retired = true;
    return !!binding;
  }

  get(number: number) {
    const binding = this.lanes.get(number);
    return binding?.retired ? undefined : binding?.lane;
  }
}

export class MediaSocket {
  private readonly socket: WebSocket;
  private readonly bindings = new LaneTable();
  private pendingSet?: { request: number; lanes: Lane[] };
  private request = 0;
  private ready = false;
  private stopped = false;
  private detail = '';
  private initialTimer?: ReturnType<typeof setTimeout>;

  constructor(client: Control, purpose: MediaPurpose, lanes: Lane[], private readonly listener: Listener, instance: string, number = 1) {
    this.pendingSet = { request: ++this.request, lanes };
    // The first goes without its number: a server without `media.connections` refuses the parameter.
    this.socket = client.media({ instance, purpose, ...(number > 1 && { connection: number }) }, this.pendingSet);
    this.socket.binaryType = 'arraybuffer';
    this.initialTimer = setTimeout(() => this.fail(MEDIA_TIMED_OUT), 12_000);
    this.socket.onopen = () => { if (!this.stopped) listener.open?.(); };
    this.socket.onmessage = ({ data }) => {
      if (this.stopped) return;
      const receivedUs = monotonicUs();
      try {
        if (typeof data === 'string') {
          const value: unknown = JSON.parse(data);
          if (!valid('MediaReply', value)) throw new Error('Invalid media reply.');
          const reply = value as MediaReply;
          if ((reply.type === 'accepted' || reply.type === 'rejected') && reply.request === this.pendingSet?.request) {
            const selected = this.pendingSet.lanes;
            this.pendingSet = undefined;
            if (reply.type === 'accepted') {
              this.bindings.accept(selected);
              this.ready = true;
              clearTimeout(this.initialTimer);
            } else if (!this.ready) this.fail(reply.error.message);
          }
          if (reply.type === 'closed' && !this.bindings.retire(reply.lane)) throw new Error('Unknown closed lane.');
          listener.reply(reply, receivedUs);
        } else {
          if (!(data instanceof ArrayBuffer)) throw new Error('Unrecognized WebSocket message.');
          const start = performance.now();
          const record = decodeRecord(data);
          const lane = this.bindings.get(record.lane);
          if (!lane) throw new Error('Binary record for an inactive lane.');
          checkLane(record, lane);
          listener.record(record, performance.now() - start);
        }
      } catch (error) {
        this.fail(error instanceof Error ? error.message : 'Invalid media message.');
      }
    };
    this.socket.onclose = (event) => {
      clearTimeout(this.initialTimer);
      if (this.stopped) return;
      // At the credential's cap: refused before anything was accepted.
      if (!this.ready && event?.code === CAP_CLOSE_CODE) this.refusedAtCap = true;
      listener.disconnected(this.detail || MEDIA_LOST);
    };
  }

  /** Whether the server refused this socket because this credential already streams in as many windows as it may. */
  refusedAtCap = false;

  /** Whether the server accepted this socket and it is still open: the server is there. */
  get isOpen() { return !this.stopped && this.ready && this.socket.readyState === WebSocket.OPEN; }

  subscribe(lanes: Lane[]) {
    if (!this.ready || this.pendingSet || this.socket.readyState !== WebSocket.OPEN) return null;
    const request = ++this.request;
    this.pendingSet = { request, lanes };
    this.send({ type: 'subscribe', request, lanes });
    return request;
  }

  playback(lane: number, action: Playback) {
    if (!this.ready || !this.bindings.get(lane) || this.socket.readyState !== WebSocket.OPEN) return null;
    const request = ++this.request;
    this.send({ type: 'playback', request, lane, action });
    return request;
  }

  send(command: Extract<MediaCommand, { type: 'clock' } | { type: 'subscribe' } | { type: 'playback' }>) {
    if (!this.stopped && this.socket.readyState === WebSocket.OPEN) this.socket.send(JSON.stringify(command));
  }

  fail(detail: string) {
    this.detail = detail;
    // Browser WebSocket.close accepts application codes, but not a locally supplied 1002.
    this.socket.close(4002, 'Media protocol failure');
  }

  close() {
    this.stopped = true;
    clearTimeout(this.initialTimer);
    // At once in every state, so a cancelled attempt never completes on the server, where it would take the place
    // of the socket opened after it. A normal closure code, as the mirror's: WebKit logs a console error for a
    // close() without one when the server does not answer the close frame. No handler of this socket runs again.
    this.socket.onopen = this.socket.onmessage = this.socket.onclose = null;
    this.socket.close(1000);
  }
}

type SetEdit = { request: number; lanes: Lane[] };
/** One lane the server has accepted and not closed, for tests and diagnostics. */
export type LaneCensus = { purpose: MediaPurpose; camera: string; stream: Lane['stream']; kind: Lane['source']['kind'] };
/** `shift`: added to what the lane numbers itself, for a view that came over from another connection (`Handover`). */
type Binding = { view: MediaChannel; lane: Lane; number: number; shift?: { epoch: number; sequence: number } };
/** `sound`: the lane the server sends sound on once it accepted, null for none. */
type SetChange = { request: number; edits: Map<MediaChannel, SetEdit>; bindings: Map<number, Binding>; sound?: number | null };
type Routed = { binding: Binding; localRequest: number; action: Playback };

export class MediaChannel {
  edit?: SetEdit;
  accepted: Lane[] = [];
  closed = false;
  private request = 1;
  /** The socket it is on: a live view has none for the moment its connection is being chosen. */
  owner?: PurposeSocket;
  heard: number | null = null;
  /** Set while it goes over to another connection. */
  handover?: Handover;
  /** The camera whose connection it goes on. */
  readonly camera: string | undefined;

  constructor(first: Lane[], readonly listener: Listener, private readonly unplaced: (view: MediaChannel) => void = () => {}) {
    this.edit = { request: 1, lanes: first };
    this.camera = first[0]?.camera_id;
  }

  /** The number of its connection, null while it has none. */
  get connection() { return this.owner?.number ?? null; }

  /** What it wants now is expected to send, in bits a second; 0 while it wants nothing (a tile out of view). */
  get bits() {
    return (this.edit?.lanes ?? this.accepted).reduce((sum, lane) =>
      sum + (this.listener.expected?.(lane) || (lane.stream === 'main' ? 2_000_000 : 300_000)), 0);
  }

  attach(owner: PurposeSocket) {
    this.owner = owner;
    if (this.heard !== null) owner.listen(this, this.heard);
  }

  subscribe(lanes: Lane[]) {
    if (this.closed || this.edit) return null;
    this.handover?.end();
    const request = ++this.request;
    this.edit = { request, lanes };
    this.owner?.schedule();
    return request;
  }

  playback(lane: number, action: Playback) {
    if (this.closed || !this.owner) return null;
    const request = ++this.request;
    return this.owner.playback(this, lane, request, action) ? request : null;
  }

  /**
   * Hear the camera of one of this view's lanes, or none (null). One lane of the whole window at a time: another view's
   * ends. It is asked for only on a lane the server has accepted already, in a change of its own, so no picture ever
   * waits for it or is refused with it.
   */
  listen(lane: number | null) {
    if (this.closed) return;
    if (lane !== null) this.handover?.end();
    this.heard = lane;
    this.owner?.listen(this, lane);
  }

  clock(at: number) { return this.owner?.clock?.estimate.read(at) ?? null; }
  wake() { this.owner?.wake(); }

  receive(record: WireRecord, parseMs: number) {
    this.listener.record(record, parseMs);
    this.handover?.delivered(record);
  }

  // Protocol errors in a view are isolated from the other views on this socket.
  fail(detail: string) { this.close(); this.listener.disconnected(detail); }
  /** `atOnce`: the window's slot is wanted back, so the socket isn't kept for the next view (`KEPT_MS`). */
  close(atOnce = false) {
    if (this.closed) return;
    this.closed = true;
    this.handover?.end();
    if (this.owner) this.owner.remove(this, atOnce);
    else this.unplaced(this);
  }
}

/**
 * How long a socket stays open with nothing on it, for the next clip, or for the camera opened from the grid and the grid
 * after it: opening one takes four or five round trips, a second or more on a server a long way off. The server closes one
 * of its own after 30 s. No longer than a hidden tab holds on (`HIDDEN_RELEASE_MS`): it keeps the window's slot.
 */
const KEPT_MS = 20_000;
/**
 * A grid that opens on a kept socket names its cameras one after another within a few milliseconds. They are waited for
 * this long, to be asked for together: the first asked for alone would cost all the others a round trip. Where the server
 * allows several live connections, they are also shared out among those together.
 */
const GATHER_MS = 20;
/** A live connection that played this long and failed is opened again with the same cameras. */
const STEADY_MS = 10_000;
/** One that didn't is left alone this long while others play, and its cameras go to those. */
const REST_MS = 60_000;
/** Cameras go over to connections opened for them once a screen has had this long to show its first pictures. */
const SETTLE_MS = 3_000;
/** How often the next one is looked for after that. */
const NEXT_MS = 250;
/** A camera whose pictures don't meet on both connections within this stays where it is. */
const MEET_MS = 10_000;

/**
 * Takes a camera that plays from one live connection to another, unseen. Browsers open one socket at a time to a server, so
 * waiting for a second and a third one would hold up the pictures of a grid by three round trips each (2026-12-29). The
 * server is asked for the same stream on the new connection too, from its last key picture on. Both carry the same pictures
 * with the same times: at one that has come on both, the view goes on with those after it from the new connection, numbered
 * on from the old one's. Its decoder hears of nothing, and gets no picture twice and misses none.
 */
class Handover {
  private readonly twin: MediaChannel;
  private readonly waiting: { record: WireRecord; parseMs: number }[] = [];
  private epoch = 0;
  private last?: { ptsUs: number; sequence: number };
  private tracksUs = -Infinity;
  private readonly timer = setTimeout(() => this.end(true), MEET_MS);

  /** `done`: told when it is over; `stay`: the view can't go over, and is to stay where it is. */
  constructor(private readonly view: MediaChannel, private readonly to: PurposeSocket, private readonly done: (stay: boolean) => void) {
    this.twin = new MediaChannel(view.accepted, {
      reply: (reply) => { if (reply.type !== 'accepted') this.end(true); },
      record: (record, parseMs) => { this.waiting.push({ record, parseMs }); this.meet(); },
      disconnected: () => this.end(),
    });
    view.handover = this;
    to.add(this.twin);
  }

  /** The view was given `record` from the connection it is on. */
  delivered({ epoch, payload }: WireRecord) {
    if (epoch !== this.epoch) this.last = undefined;
    this.epoch = epoch;
    if (payload.kind === 'picture' && !payload.still) this.last = payload;
    else if (payload.kind === 'tracks') this.tracksUs = payload.sampleUs;
    this.meet();
  }

  private meet() {
    const { last, view, to, waiting } = this;
    if (!last || !this.twin.clock(monotonicUs())) return;
    const at = waiting.findIndex(({ record: { payload } }) => payload.kind === 'picture' && !payload.still && payload.ptsUs === last.ptsUs);
    if (at < 0) return;
    const { epoch, payload } = waiting[at].record;
    const shift = { epoch: this.epoch - epoch, sequence: last.sequence - (payload as { sequence: number }).sequence };
    this.finish();
    view.owner?.remove(view, false);
    to.adopt(this.twin, view, shift);
    // Boxes of the pictures before may be on their way on the old connection still.
    waiting.forEach(({ record, parseMs }, index) => {
      if (view.closed || view.owner !== to) return;
      if (index > at || (record.epoch === epoch && record.payload.kind === 'tracks' && record.payload.sampleUs > this.tracksUs)) view.receive(shifted(record, shift), parseMs);
    });
    this.done(false);
  }

  private finish() {
    clearTimeout(this.timer);
    this.view.handover = undefined;
  }

  end(stay = false) {
    if (this.view.handover !== this) return;
    this.finish();
    this.twin.close();
    this.done(stay);
  }
}

function shifted(record: WireRecord, shift: Binding['shift']): WireRecord {
  if (!shift) return record;
  const { payload } = record;
  return { ...record, epoch: record.epoch + shift.epoch,
    payload: payload.kind === 'picture' ? { ...payload, sequence: payload.sequence + shift.sequence } : payload };
}

class PurposeSocket {
  private socket?: MediaSocket;
  private readonly views = new Set<MediaChannel>();
  private bindings = new Map<number, Binding>();
  // Accepted lanes the server has closed since: still bound (a number is reused only after an accepted omission).
  private readonly ended = new Set<number>();
  private replacing?: SetChange;
  private readonly commands = new Map<number, Routed>();
  private readonly positions = new Map<number, { request: number; local: number }>();
  /** Views whose changes were refused together: each is asked for by itself, so only the one at fault goes without. */
  private readonly apart = new Set<MediaChannel>();
  /** The lane to be heard, and the one the server sends sound on. */
  private listening: { view: MediaChannel; lane: number } | null = null;
  private hearing: number | null = null;
  private scheduled = false;
  private checking = false;
  private established = false;
  private openedWithLanes = false;
  private wokeAt = -Infinity;
  private readonly backoff = new Backoff();
  private retry?: ReturnType<typeof setTimeout>;
  /** Set while the socket is kept, or opened, with no view on it (`KEPT_MS`). */
  private kept?: ReturnType<typeof setTimeout>;
  private acceptedAt = -Infinity;
  readonly clock?: LiveClock;

  constructor(private readonly session: MediaSession, private readonly purpose: MediaPurpose, readonly number = 1) {
    if (purpose === 'live') {
      this.clock = new LiveClock((probe) => this.socket?.send(probe), () => {
        for (const view of this.views) view.listener.realign?.();
      });
    }
  }

  add(view: MediaChannel) {
    this.views.add(view);
    clearTimeout(this.kept);
    this.kept = undefined;
    view.attach(this);
    this.schedule();
  }

  /** `view` takes the place of `twin`, with its lanes as they are. */
  adopt(twin: MediaChannel, view: MediaChannel, shift: Binding['shift']) {
    for (const binding of this.bindings.values()) if (binding.view === twin) Object.assign(binding, { view, shift });
    twin.closed = true;
    this.views.delete(twin);
    this.add(view);
  }

  /** The views on it. */
  get all(): Iterable<MediaChannel> { return this.views; }

  /** Another connection's camera is heard now. */
  silence() {
    if (!this.listening) return;
    this.listening = null;
    this.schedule();
  }

  listen(view: MediaChannel, lane: number | null) {
    if (lane !== null && this.purpose === 'live') this.session.live.heardOn(this);
    if (lane === null ? this.listening?.view !== view : this.listening?.view === view && this.listening.lane === lane) return;
    this.listening = lane === null ? null : { view, lane };
    this.schedule();
  }

  /** The number of the lane to be heard, once the server has it; null for none. */
  private wantedSound(): number | null {
    const { listening } = this;
    if (!listening) return null;
    const found = [...this.bindings.values()].find((item) => item.view === listening.view && item.lane.lane === listening.lane);
    return found && !this.ended.has(found.number) ? found.number : null;
  }

  /** Whether this purpose's socket is open and accepted. */
  get connected() { return this.socket?.isOpen ?? false; }

  /** Whether any view uses this purpose's socket. */
  get used() { return this.views.size > 0; }

  census(): LaneCensus[] {
    if (!__SW_TEST_HOOKS__ || !this.socket) return [];
    return [...this.bindings].filter(([number]) => !this.ended.has(number)).map(([, { lane }]) =>
      ({ purpose: this.purpose, camera: lane.camera_id, stream: lane.stream, kind: lane.source.kind }));
  }

  wake() {
    const now = performance.now();
    if (now - this.wokeAt < 200) return;
    this.wokeAt = now;
    this.clock?.wake();
  }

  /** Its socket is opened ready for what may come soon (a recording, a camera from another connection), unless there is one. */
  warm() {
    if (this.views.size || this.kept || this.session.ended || this.session.slotBlocked) return;
    this.keep();
    this.schedule();
  }

  private keep() {
    clearTimeout(this.kept);
    this.kept = setTimeout(() => {
      this.kept = undefined;
      this.clearSocket();
    }, KEPT_MS);
  }

  remove(view: MediaChannel, atOnce: boolean) {
    this.views.delete(view);
    this.apart.delete(view);
    if (this.listening?.view === view) this.listening = null;
    for (const [request, command] of this.commands) if (command.binding.view === view) this.commands.delete(request);
    if (!this.views.size) {
      if (this.connected && !atOnce) {
        this.keep();
        this.schedule();
      } else this.clearSocket();
      this.session.unused();
    } else this.schedule();
  }

  stop(reason: string) {
    const views = [...this.views];
    this.views.clear();
    this.clearSocket();
    for (const view of views) {
      view.handover?.end();
      view.closed = true;
      view.listener.disconnected(reason);
    }
  }

  schedule() {
    if (this.scheduled) return;
    this.scheduled = true;
    queueMicrotask(() => { this.scheduled = false; this.sync(); });
  }

  playback(view: MediaChannel, localLane: number, localRequest: number, action: Playback) {
    const binding = [...this.bindings.values()].find((item) => item.view === view && item.lane.lane === localLane);
    if (!binding) return false;
    let outgoing = action;
    if (action.op === 'credit') {
      // For the command answered last, or for one still on its way (its first credit goes with it).
      const position = this.positions.get(binding.number);
      const request = position?.local === action.for_request ? position.request
        : [...this.commands].find(([, sent]) => sent.binding === binding && sent.localRequest === action.for_request)?.[0];
      if (request === undefined) return false;
      outgoing = { ...action, for_request: request };
    }
    const request = this.socket?.playback(binding.number, outgoing);
    if (request == null) return false;
    this.commands.set(request, { binding, localRequest, action });
    return true;
  }

  private clearSocket() {
    const held = this.holds;
    clearTimeout(this.kept);
    this.kept = undefined;
    this.socket?.close();
    this.socket = undefined;
    this.established = false;
    this.openedWithLanes = false;
    this.replacing = undefined;
    this.hearing = null;
    this.bindings.clear();
    this.ended.clear();
    this.apart.clear();
    this.commands.clear();
    this.positions.clear();
    clearTimeout(this.retry);
    this.retry = undefined;
    this.clock?.stop();
    if (this.clock) this.clock.estimate = new ClockEstimate();
    if (held) this.session.released();
  }

  /** Whether this purpose holds a socket, open or opening. */
  get holds() { return this.socket !== undefined; }

  private async disconnected(detail: string) {
    if (this.socket?.refusedAtCap) {
      // Too many windows: the views keep what they asked for and wait, with no socket and no retry of their
      // own, until the session hears a slot freed (or its slow timer runs out) and asks again.
      this.clearSocket();
      // One opened ahead (`warm`) had nothing to show yet: there is nothing to wait for.
      if (this.views.size) this.session.slotRefused();
      return;
    }
    if (!this.established && this.openedWithLanes && this.views.size > 1) {
      this.clearSocket();
      this.schedule();
      return;
    }
    const lostAt = performance.now();
    const affected = [...this.views];
    for (const view of affected) view.handover?.end();
    if (this.purpose === 'live') this.session.live.lost(this, this.established && lostAt - this.acceptedAt >= STEADY_MS);
    this.views.clear();
    this.clearSocket();
    this.checking = true;
    const permitted = await this.session.checkSession();
    this.checking = false;
    for (const view of affected) {
      if (view.closed) continue;
      view.closed = true;
      view.listener.disconnected(permitted ? detail : 'Session ended.', lostAt);
    }
    if (permitted) this.schedule();
  }

  private sync() {
    if (this.replacing || this.checking || this.retry || (!this.views.size && !this.kept) || this.session.ended || (this.session.slotBlocked && !this.socket)) return;
    const edits = new Map<MediaChannel, SetEdit>();
    const bindings = new Map<number, Binding>();
    // Every change waiting goes in one request, or one at a time after a request of several was refused.
    const alone: MediaChannel | undefined = this.apart.values().next().value;
    let candidate = 1;
    for (const view of this.views) {
      const edit = !alone || view === alone ? view.edit : undefined;
      if (edit) edits.set(view, edit);
      for (const lane of edit?.lanes ?? view.accepted) {
        const current = [...this.bindings.values()].find((item) => item.view === view && item.lane.lane === lane.lane);
        if (current) bindings.set(current.number, current);
        else {
          while (bindings.has(candidate) || this.bindings.has(candidate)) candidate++;
          if (candidate > 65535) throw new Error('Media lane numbers were exhausted.');
          bindings.set(candidate, { view, lane, number: candidate++ });
        }
      }
    }
    const settled = !edits.size && bindings.size === this.bindings.size;
    // The sound changes on its own, between other changes, and stays as it is through them.
    const sound = settled && this.socket ? this.wantedSound() : this.hearing;
    if (settled && sound === this.hearing && (this.socket || this.views.size)) return;
    const lanes = [...bindings.values()].map(({ lane, number }) => ({ ...lane, lane: number, ...(number === sound && { sound: true }) }));
    if (!this.socket) {
      const deferred = this.views.size > 1 || new TextEncoder().encode(JSON.stringify({ request: 1, lanes })).length > 4096;
      this.openedWithLanes = !deferred && lanes.length > 0;
      try {
        this.socket = new MediaSocket(this.session.client, this.purpose, deferred ? [] : lanes, {
          open: () => this.clock?.start(),
          reply: (message, at) => this.reply(message, at),
          record: (record, parseMs) => {
            if (record.payload.kind === 'picture') this.clock?.estimate.came(record.payload.arrivalUs, monotonicUs());
            const binding = this.bindings.get(record.lane);
            if (binding && this.views.has(binding.view)) binding.view.receive(shifted({ ...record, lane: binding.lane.lane }, binding.shift), parseMs);
          },
          disconnected: (message) => { void this.disconnected(message); },
        }, this.session.instance, this.number);
        this.replacing = deferred ? { request: 1, edits: new Map(), bindings: new Map() } : { request: 1, edits, bindings };
      } catch (error) {
        void this.disconnected(error instanceof Error ? error.message : 'Could not open media socket.');
      }
    } else {
      const request = this.socket.subscribe(lanes);
      if (request !== null) this.replacing = { request, edits, bindings, sound: sound !== null && bindings.has(sound) ? sound : null };
    }
  }

  private reply(message: MediaReply, at: number) {
    if (message.type === 'clock') { this.clock?.reply(message, at); return; }
    if (message.type === 'accepted' || message.type === 'rejected') {
      const change = this.replacing;
      if (change?.request === message.request) {
        this.replacing = undefined;
        if (message.type === 'accepted') {
          if (!this.established) {
            this.acceptedAt = performance.now();
            this.session.slotTaken();
          }
          this.established = true;
          this.backoff.reset();
          for (const number of this.bindings.keys()) if (!change.bindings.has(number)) this.positions.delete(number);
          for (const number of this.ended) if (!change.bindings.has(number)) this.ended.delete(number);
          this.bindings = change.bindings;
          this.hearing = change.sound ?? null;
          if (this.purpose === 'archive' && this.listening) this.hearFirst(change);
        } else if (change.sound != null && change.sound !== this.hearing && message.error.code !== 'unavailable') {
          // Only the sound was asked for, and refused: every lane goes on as it was.
          const refused = this.listening?.view;
          this.listening = null;
          refused?.listener.refusedSound?.(message.error.code);
          this.schedule();
          return;
        } else if (change.bindings.size < this.bindings.size && [...change.bindings.keys()].every((lane) => this.bindings.has(lane))) {
          this.retryOmission();
          return;
        } else if (change.edits.size > 1 && message.error.code !== 'rate_limited') {
          // One camera refused refuses them all, and nothing running was touched. The rate limit is no camera's fault, and
          // asking for each now would only run into it again.
          for (const view of change.edits.keys()) if (!view.closed) this.apart.add(view);
          this.schedule();
          return;
        }
        for (const [view, edit] of change.edits) {
          this.apart.delete(view);
          if (view.closed) continue;
          if (message.type === 'accepted') view.accepted = edit.lanes;
          view.edit = undefined;
          if (message.type === 'accepted') view.listener.reply({ ...message, request: edit.request }, at);
          else view.listener.reply({ ...message, request: edit.request }, at, change.bindings.size);
        }
        if (message.type === 'accepted' || change.edits.size) this.schedule();
        else if (message.error.code === 'unavailable') this.retryOmission();
        return;
      }
    }
    if (message.type === 'closed' || message.type === 'gap') {
      const binding = this.bindings.get(message.lane);
      if (binding && message.type === 'closed') this.ended.add(message.lane);
      if (!binding || !this.views.has(binding.view)) return;
      if (message.type === 'closed') {
        this.positions.delete(message.lane);
        binding.view.listener.reply({ ...message, lane: binding.lane.lane }, at);
      } else {
        const position = this.positions.get(message.lane);
        if (position?.request === message.request) {
          binding.view.listener.reply({ ...message, lane: binding.lane.lane, request: position.local }, at);
        }
      }
      return;
    }
    const routed = this.commands.get(message.request);
    if (!routed) return;
    this.commands.delete(message.request);
    const { binding, localRequest, action } = routed;
    if (binding.view.closed) return;
    if (message.type === 'positioned') {
      this.positions.set(binding.number, { request: message.request, local: localRequest });
      binding.view.listener.reply({ ...message, request: localRequest, lane: binding.lane.lane }, at);
    } else {
      if (message.type === 'accepted' && action.op === 'pause') this.positions.delete(binding.number);
      binding.view.listener.reply({ ...message, request: localRequest }, at);
    }
  }

  /**
   * A recording that is heard got a new lane: its sound is asked for before the view hears of the lane, so ahead of the play
   * it sends then. Asked after it, the first second would come without. It is still a change of its own, refused alone.
   */
  private hearFirst({ edits }: SetChange) {
    for (const [view, edit] of edits) {
      if (view.closed) continue;
      view.accepted = edit.lanes;
      view.edit = undefined;
    }
    this.sync();
  }

  private retryOmission() {
    this.retry = setTimeout(() => {
      this.retry = undefined;
      this.schedule();
    }, this.backoff.delay());
  }
}

/**
 * The live sockets of one tab, under its one instance (`media.connections`): a lost packet holds up everything behind it on
 * its connection, so the cameras are spread over up to three (`LiveSpread`). None waits for a connection to open: it starts
 * on one that is, and goes over once its own is there (`Handover`). From then on it stays, whatever it asks for. When a
 * connection fails, its views alone hear of it and open again, as after a single one's.
 */
class LiveSockets {
  private readonly links: PurposeSocket[] = [];
  private readonly spread: LiveSpread;
  /** Views whose connection is being chosen. */
  private readonly fresh = new Set<MediaChannel>();
  private gathering?: ReturnType<typeof setTimeout>;
  private placing = false;
  /** The connections that failed early, and until when nothing is put on them. */
  private readonly resting = new Map<number, number>();
  /** Set while a camera isn't on the connection meant for it. */
  private arranging?: ReturnType<typeof setTimeout>;
  private handing = false;
  /** The grid went back to its main streams: its cameras are spread anew once those are asked for. */
  private grown = false;

  constructor(private readonly session: MediaSession, set?: number) { this.spread = new LiveSpread(set); }

  open(lanes: Lane[], listener: Listener, several: boolean) {
    this.spread.several = several;
    const view = new MediaChannel(lanes, listener, (gone) => {
      this.fresh.delete(gone);
      this.session.unused();
    });
    this.fresh.add(view);
    // The first camera goes at once, with its connection. Those that come while there is one are gathered; on a server
    // that allows a single connection, only when nothing plays on it.
    if (this.spread.limit > 1 ? this.holds : this.connected && !this.links.some((link) => link.used)) {
      this.gathering ??= setTimeout(() => this.place(), GATHER_MS);
    } else if (this.spread.limit === 1) this.place();
    else if (!this.placing) {
      this.placing = true;
      queueMicrotask(() => { this.placing = false; this.place(); });
    }
    return view;
  }

  private get views() { return this.links.flatMap((link) => [...link.all]); }

  /** What the cameras of these views are expected to send, in bits a second. */
  private wanted(views: readonly MediaChannel[]) {
    const wanted = new Map<string, number>();
    for (const { camera, bits } of views) if (camera !== undefined && bits > 0) wanted.set(camera, (wanted.get(camera) ?? 0) + bits);
    return wanted;
  }

  /** The connections not to use now, and those open already. */
  private get usable() {
    const now = performance.now();
    for (const [number, until] of this.resting) if (until <= now) this.resting.delete(number);
    return [new Set(this.resting.keys()), new Set(this.links.filter((link) => link.holds).map((link) => link.number))] as const;
  }

  /** The cameras want their main streams again: like those of a grid that opens, they go over to connections of their own. */
  respread() {
    this.grown = true;
    clearTimeout(this.arranging);
    this.arranging = setTimeout(() => this.arrange(), SETTLE_MS);
  }

  /** Whether the cameras are on as many connections as a grid that opens with what they want now gets. */
  get isSpread() {
    const views = this.views.filter(({ bits }) => bits > 0);
    return new Set(views.map(({ connection }) => connection)).size >= this.spread.needed(this.wanted(views));
  }

  private place() {
    clearTimeout(this.gathering);
    this.gathering = undefined;
    const views = [...this.views, ...this.fresh];
    this.spread.keep(new Set(views.map(({ camera }) => camera)));
    this.spread.place(this.wanted(views), ...this.usable);
    const fresh = [...this.fresh];
    this.fresh.clear();
    for (const view of fresh) {
      const own = this.link(this.spread.places.get(view.camera ?? '') ?? 1);
      (own.connected ? own : this.links.find((link) => link.connected) ?? this.links.find((link) => link.holds || link.used) ?? own).add(view);
    }
    clearTimeout(this.arranging);
    this.arranging = setTimeout(() => this.arrange(), SETTLE_MS);
  }

  /** Takes the next camera that isn't on its own connection there. */
  private arrange() {
    this.arranging = undefined;
    if (this.grown) {
      this.grown = false;
      this.spread.respread(this.wanted(this.views), ...this.usable);
    }
    const astray = this.views.filter(({ camera, connection }) => (this.spread.places.get(camera ?? '') ?? connection) !== connection);
    if (!astray.length || this.session.ended) return;
    this.arranging = setTimeout(() => this.arrange(), NEXT_MS);
    // One that is heard stays while it is: its sound would break off.
    const view = astray.find(({ edit, accepted, heard }) => !edit && accepted.length === 1 && heard === null);
    if (!view || this.handing) return;
    const to = this.link(this.spread.places.get(view.camera!)!);
    if (!to.connected) { to.warm(); return; }
    this.handing = true;
    new Handover(view, to, (stay) => {
      this.handing = false;
      if (stay && view.owner) this.spread.places.set(view.camera!, view.owner.number);
    });
  }

  private link(number: number) {
    let link = this.links.find((each) => each.number === number);
    if (!link) this.links.push(link = new PurposeSocket(this.session, 'live', number));
    return link;
  }

  /** `link` failed; `steady`: after playing for a while. */
  lost(link: PurposeSocket, steady: boolean) {
    // With none left that plays, the server or the network went: every one may be tried again.
    if (!this.links.some((other) => other !== link && other.connected && other.used)) this.resting.clear();
    else if (!steady) {
      this.resting.set(link.number, performance.now() + REST_MS);
      this.spread.forget(link.number);
      this.place();
    }
  }

  /** One camera of the window is heard at a time, also across connections. */
  heardOn(link: PurposeSocket) { for (const other of this.links) if (other !== link) other.silence(); }

  get connected() { return this.links.some((link) => link.connected); }
  get used() { return this.fresh.size > 0 || this.links.some((link) => link.used); }
  get holds() { return this.links.some((link) => link.holds); }
  schedule() { for (const link of this.links) link.schedule(); }
  census() { return this.links.flatMap((link) => link.census()); }

  stop(reason: string) {
    clearTimeout(this.gathering);
    clearTimeout(this.arranging);
    this.gathering = this.arranging = undefined;
    const views = [...this.fresh];
    this.fresh.clear();
    for (const link of this.links) link.stop(reason);
    for (const view of views) {
      view.closed = true;
      view.listener.disconnected(reason);
    }
  }
}

/** Whether something said on the slot channel is a notice: a window let its slot go, naming its credential. */
function isSlotNotice(data: unknown): data is SlotNotice {
  return typeof data === 'object' && data !== null && (data as SlotNotice).type === 'freed' && typeof (data as SlotNotice).principal === 'string';
}

/** One tab instance, with independently multiplexed live and archive sockets: up to three for live video, one for recordings. */
export class MediaSession {
  readonly instance = crypto.randomUUID();
  readonly live: LiveSockets;
  private readonly archive = new PurposeSocket(this, 'archive');
  private auth?: Promise<boolean>;
  ended = false;
  /** Whether the line carries the grid's main streams. It outlives a lost connection: the next one goes over the same line. */
  readonly line = new LinePressure();
  /**
   * Too many windows: the server refused this window's socket because its credential already
   * streams in as many windows as it may. `waitingForSlot` from then until a socket is accepted (what the page says);
   * `slotBlocked` while no socket may be opened, until a slot is heard freed or the slow timer runs out.
   */
  waitingForSlot = false;
  slotBlocked = false;
  /** A socket of this window was accepted since it last held none: it has a slot to let go. */
  private admitted = false;
  private slotTimer?: ReturnType<typeof setTimeout>;
  /**
   * When the waiting window next asks, on the monotonic clock (`performance.now()`), so the wall clock being set back
   * cannot make a later ask look sooner: a notice only ever brings it earlier.
   */
  private slotDue = Infinity;
  private channel?: BroadcastChannel | null;
  /** This window's credential (its `principal_id`), which slot notices are scoped to; null when /session failed. */
  private principal?: Promise<string | null>;
  /** The credential, once the server has said it (`principalId`). */
  private knownPrincipal: string | null = null;

  /** `connections`: the number of live connections, set for a comparison (`CONNECTIONS_KEY`). */
  constructor(readonly client: Control, private readonly signedOut: () => void = () => {}, connections?: number) {
    this.live = new LiveSockets(this, connections);
  }

  /** A socket was refused at the cap: wait for a slot, asking again only when one is heard freed or after a while. */
  slotRefused() {
    this.slotBlocked = true;
    if (this.linkOpen()) {
      // Refused just before another of this window's sockets got the slot, which it shares: it may ask again soon.
      this.askAfter(SLOT_FREED_DELAY_MS[0]);
      return;
    }
    this.waitingForSlot = true;
    this.listen();
    this.askAfter(SLOT_RETRY_MS * (0.8 + 0.4 * Math.random()));
  }

  /** A socket of this window was accepted: it has its slot. */
  slotTaken() {
    this.admitted = true;
    // Its other sockets, refused before this one got in, come in with it.
    if (this.slotBlocked) queueMicrotask(() => this.scheduleAll());
    this.waitingForSlot = this.slotBlocked = false;
    clearTimeout(this.slotTimer);
    this.slotTimer = undefined;
    this.slotDue = Infinity;
    // Known before the slot is let go, so the notice goes at once.
    void this.principalId();
  }

  /**
   * A socket of this window closed: once none is held, live or recorded, the slot it had is free, and the other windows of
   * its credential hear so (the notice names the credential admitted).
   */
  released() {
    if (!this.admitted || this.live.holds || this.archive.holds) return;
    this.admitted = false;
    this.listen();
    void this.principalId().then((principal) => {
      if (principal) this.channel?.postMessage({ type: 'freed', principal } satisfies SlotNotice);
    });
  }

  /**
   * A purpose lost its last view: with nothing left to stream, the window says it waits for nothing. It still asks for
   * no socket until a slot is heard freed or its timer runs out, so a screen changing in a waiting window (the grid,
   * then a camera view) does not ask the server again.
   */
  unused() {
    if (this.live.used || this.archive.used) return;
    this.waitingForSlot = false;
  }

  /** A view opened: in a window still held back from asking, it waits again for a slot, and says so. */
  viewOpened() {
    if (this.slotBlocked && !this.linkOpen()) this.waitingForSlot = true;
  }

  /** Asks again after `delay`, unless already due sooner: a notice brings the next ask earlier, never later. */
  private askAfter(delay: number) {
    const due = performance.now() + delay;
    if (this.slotTimer !== undefined && this.slotDue <= due) return;
    clearTimeout(this.slotTimer);
    this.slotDue = due;
    this.slotTimer = setTimeout(() => {
      this.slotTimer = undefined;
      this.slotDue = Infinity;
      if (!this.slotBlocked || this.ended) return;
      this.slotBlocked = false;
      this.scheduleAll();
    }, delay);
  }

  private scheduleAll() {
    this.live.schedule();
    this.archive.schedule();
  }

  /**
   * The other windows of this browser say on this channel when they let a slot go, naming their credential. A waiting
   * window heeds only a notice of its own credential, and ignores anything else said on the channel.
   */
  private listen() {
    if (this.channel !== undefined) return;
    this.channel = typeof BroadcastChannel === 'function' ? new BroadcastChannel(SLOT_CHANNEL) : null;
    if (this.channel) {
      this.channel.onmessage = ({ data }: MessageEvent<unknown>) => {
        if (!this.slotBlocked || !isSlotNotice(data)) return;
        void this.principalId().then((principal) => {
          if (!this.slotBlocked || !principal || data.principal !== principal) return;
          const [low, high] = SLOT_FREED_DELAY_MS;
          this.askAfter(low + (high - low) * Math.random());
        });
      };
    }
  }

  /** This window's credential, asked of the server once. */
  private principalId() {
    // Asked inside a promise, so a client that cannot ask (or one that throws) leaves the notices out, never the caller.
    return this.principal ??= Promise.resolve()
      .then(() => this.client.session())
      .then((result) => result.ok ? result.value.principal_id : null)
      .catch(() => null)
      .then((principal) => this.knownPrincipal = principal);
  }

  /**
   * The credential this window's media was admitted with while a socket is open and accepted, once known; null
   * otherwise. The page names it when the window closes.
   */
  admittedPrincipal(): string | null { return this.linkOpen() ? this.knownPrincipal : null; }

  /** `several`: the server lets one window hold several live connections (`media.connections`). */
  open(purpose: MediaPurpose, lanes: Lane[], listener: Listener, several = false) {
    if (this.ended) throw new Error('Session ended.');
    this.viewOpened();
    if (purpose === 'live') return this.live.open(lanes, listener, several);
    const view = new MediaChannel(lanes, listener);
    this.archive.add(view);
    return view;
  }

  /** A recording may be asked for soon (`PurposeSocket.warm`). */
  warm() { this.archive.warm(); }

  /** Whether any media socket is open and accepted: the page counts the server as there while one is. */
  linkOpen() { return !this.ended && (this.live.connected || this.archive.connected); }

  /** The lanes the server has accepted and not closed, on every socket. */
  census(): LaneCensus[] { return __SW_TEST_HOOKS__ ? [...this.live.census(), ...this.archive.census()] : []; }

  checkSession() {
    return this.auth ??= this.client.info().then((result) => {
      if (!result.ok && result.kind === 'api' && result.status === 401) {
        this.ended = true;
        this.live.stop('Session ended.');
        this.archive.stop('Session ended.');
        this.signedOut();
      }
      return !this.ended;
    }).catch(() => !this.ended).finally(() => { this.auth = undefined; });
  }
}
