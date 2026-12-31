import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Asks } from '../src/lib/sw/asks';
import { drawSnapshotBoxes, PendingSnapshots, SNAPSHOT_BOX_WIDTH, wholePixels, type Snapshot } from '../src/lib/sw/snapshot';
import type { DrawnBox } from '../src/lib/sw/overlays';

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });

const snapshot: Snapshot = { blob: new Blob(['x']), ptsUs: 5, width: 3840, height: 2160 };

describe('a part of the picture that is sent to be enhanced', () => {
  it('has every pixel in view, whole, and no more than the server takes', () => {
    expect(wholePixels({ x: 0.25, y: 0.5, w: 0.25, h: 0.25 }, 3840, 2160, 1920)).toEqual({ x: 960, y: 1080, width: 960, height: 540 });
    expect(wholePixels({ x: 0.1001, y: 0, w: 0.2, h: 1 }, 1000, 500, 1920)).toEqual({ x: 100, y: 0, width: 201, height: 500 });
    // Half a screen pixel over 1920 is a rounding, and past the edge there is nothing.
    expect(wholePixels({ x: 0.2501, y: 0.5, w: 0.5, h: 0.6 }, 3840, 2160, 1920)).toEqual({ x: 960, y: 1080, width: 1920, height: 1080 });
    expect(wholePixels({ x: 0, y: 0, w: 0, h: 1 }, 3840, 2160, 1920)).toBeNull();
  });
});

describe('snapshots waiting for a picture (worker side)', () => {
  it('the next picture painted answers every one waiting, once', async () => {
    const pending = new PendingSnapshots(1_000);
    const answers: (Snapshot | null)[] = [];
    void pending.wait().then((s) => answers.push(s));
    void pending.wait().then((s) => answers.push(s));
    expect(pending.any).toBe(true);
    // Node has no OffscreenCanvas: the picture cannot be drawn, and each is answered with null, at once.
    pending.take({ displayWidth: 3840, displayHeight: 2160 } as VideoFrame, 7);
    expect(pending.any).toBe(false);
    await vi.runAllTimersAsync();
    expect(answers).toEqual([null, null]);
  });

  it('one waiting for a picture is answered only by that picture (its time and sequence); a picture that cannot be captured answers null without throwing', async () => {
    const pending = new PendingSnapshots(1_000);
    const answers: (Snapshot | null | string)[] = [];
    void pending.wait({ ptsUs: 7, sequence: 41 }).then((s) => answers.push(s));
    // Another picture (the target of a jump): it keeps waiting.
    pending.take({ displayWidth: 3840, displayHeight: 2160 } as VideoFrame, 17, 60);
    // The same time from another sequence is another picture.
    pending.take({ displayWidth: 3840, displayHeight: 2160 } as VideoFrame, 7, 42);
    await vi.advanceTimersByTimeAsync(10);
    expect(answers).toEqual([]);
    expect(pending.any).toBe(true);
    // A frame already closed: drawing it throws; the snapshot is null and the caller (the render loop) goes on.
    const closed = { get displayWidth(): number { throw new Error('closed'); }, displayHeight: 2160 } as unknown as VideoFrame;
    expect(() => pending.take(closed, 7, 41)).not.toThrow();
    await vi.advanceTimersByTimeAsync(10);
    expect(answers).toEqual([null]);
    expect(pending.any).toBe(false);
  });

  it('gives up after its time, and a closed view answers null', async () => {
    const pending = new PendingSnapshots(1_000);
    const late = pending.wait();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(await late).toBeNull();
    expect(pending.any).toBe(false);
    const closed = pending.wait();
    pending.clear();
    expect(await closed).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe('boxes drawn into a snapshot', () => {
  const walker: DrawnBox = { identity: 'w', trackId: 'w', x: 0.25, y: 0.25, width: 0.1, height: 0.3, classCode: 1, parent: 1, className: 'person',
    confidence: 0.9, status: 'measured', dashed: false, still: false, opacity: 1, number: 1, firstUs: 0, measuredUs: 0 };
  /** A context that keeps each stroke's width and colour, and each text with its font. */
  function context(width: number, height: number) {
    const ops: { op: string; line?: number; style?: string; font?: string; text?: string }[] = [];
    const ctx = {
      canvas: { width, height }, globalAlpha: 1, lineWidth: 1, strokeStyle: '', fillStyle: '', font: '', textBaseline: '', letterSpacing: '0px',
      setLineDash() {}, beginPath() {}, moveTo() {}, lineTo() {}, arcTo() {}, closePath() {},
      stroke() { ops.push({ op: 'stroke', line: this.lineWidth, style: this.strokeStyle }); },
      fill() { ops.push({ op: 'fill', style: this.fillStyle }); },
      fillRect() {}, fillText(text: string) { ops.push({ op: 'text', text, font: this.font }); },
      measureText(text: string) { return { width: text.length * 6 }; },
    };
    return { ctx: ctx as unknown as OffscreenCanvasRenderingContext2D, ops };
  }

  it('lays them out at the large tier, as on a picture 1920 px wide, scaled to the picture by its width', () => {
    expect(SNAPSHOT_BOX_WIDTH).toBe(1920);
    for (const [width, height] of [[3840, 2160], [1920, 1080], [640, 360]]) {
      const { ctx, ops } = context(width, height);
      drawSnapshotBoxes(ctx, [walker], width, height);
      const scale = width / 1920;
      // The large tier's 2.5 px line and its halo, and an 11 px label, all scaled.
      expect(ops.filter((op) => op.op === 'stroke').map((op) => op.line), `${width} px`).toEqual([(2.5 + 2) * scale, 2.5 * scale]);
      expect(ops.find((op) => op.op === 'stroke' && op.line === 2.5 * scale)?.style).toBe('rgba(255, 116, 0, 1)');
      expect(ops.find((op) => op.op === 'text')).toMatchObject({ text: 'PERSON', font: expect.stringMatching(new RegExp(`^700 ${11 * scale}px `)) });
    }
  });

  it('draws nothing with no boxes or no picture size', () => {
    const { ctx, ops } = context(1920, 1080);
    drawSnapshotBoxes(ctx, [], 1920, 1080);
    drawSnapshotBoxes(ctx, [walker], 0, 1080);
    expect(ops).toEqual([]);
  });

  it('waits with or without boxes, each answered by the next picture', async () => {
    const pending = new PendingSnapshots(1_000);
    const asked: string[] = [];
    const answers: (Snapshot | null)[] = [];
    void pending.wait(undefined, true).then((s) => answers.push(s));
    void pending.wait().then((s) => answers.push(s));
    pending.take({ displayWidth: 3840, displayHeight: 2160 } as VideoFrame, 7, undefined, () => { asked.push('boxes'); return [walker]; });
    await vi.runAllTimersAsync();
    // The boxes are asked for once, for the snapshot that wants them; Node cannot draw the picture, so both are null.
    expect(asked).toEqual(['boxes']);
    expect(answers).toEqual([null, null]);
  });
});

describe('asking the media worker (page side)', () => {
  it('matches answers to requests, ignores strangers, and gives up after its time', async () => {
    const asks = new Asks<Snapshot | null>(null, 2_000);
    const sent: number[] = [];
    const first = asks.ask((request) => sent.push(request));
    const second = asks.ask((request) => sent.push(request));
    expect(sent).toEqual([1, 2]);
    asks.answer(2, snapshot);
    asks.answer(9, snapshot);
    expect(await second).toBe(snapshot);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(await first).toBeNull();
    const cleared = asks.ask(() => {});
    asks.clear();
    expect(await cleared).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
  });
});
