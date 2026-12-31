import { describe, expect, it } from 'vitest';
import type { EventPart } from '../src/ui/camera-save';
import { PendingParts, pendingPartsFor, type PartSubject } from '../src/ui/pending-parts';
import type { SessionEvents } from '../src/ui/session';

// A later part of an event still to be saved: kept per sign-in by the event that started it
// (a row by its incidents, or a clip on its own) and its camera, with its range as first offered, whatever the screens
// do meanwhile; it goes when it is saved, let go, or the sign-in ends.

const S = 1_000_000;
const T = 1_797_000_000 * S;
const part = (startS: number, endS: number, n = 2): EventPart => ({ range: { start_us: T + startS * S, end_us: T + endS * S }, part: n });
const row = (...ids: string[]): PartSubject => ({ cameraId: 'cam-1', kind: 'row', ids });
const clip = (id: string, cameraId = 'cam-1'): PartSubject => ({ cameraId, kind: 'clip', ids: [id] });

/** A sign-in's events handle, as far as the store needs one: `own`, and its end. */
function signIn() {
  const owned: { dispose(): void }[] = [];
  const events = { own: <T extends { dispose(): void }>(thing: T) => { owned.push(thing); return thing; } } as unknown as SessionEvents;
  return { events, end: () => { for (const thing of owned) thing.dispose(); } };
}

describe('a pending part', () => {
  it('belongs to the event that started it, with its range as first offered: through the event closing or gaining a clip, and switching events', () => {
    const parts = new PendingParts();
    parts.settle(row('a', 'b'), part(20, 30));
    // The same row after it closed, and after it gained a clip: the part as it was offered.
    expect(parts.find(row('a', 'b'))?.next).toEqual(part(20, 30));
    expect(parts.find(row('a', 'b', 'c'))?.next).toEqual(part(20, 30));
    expect(parts.find(row('b'))?.next).toEqual(part(20, 30));
    // Another event, the same camera's: none; back to the first, still there.
    expect(parts.find(row('d'))).toBeNull();
    expect(parts.find(clip('d'))).toBeNull();
    expect(parts.find(row('a', 'b'))?.next).toEqual(part(20, 30));
    // A clip on its own is not the group it belongs to, nor the other way round.
    expect(parts.find(clip('a'))).toBeNull();
    parts.settle(clip('e'), part(40, 50));
    expect(parts.find(row('e', 'f'))).toBeNull();
    expect(parts.find(clip('e'))?.next).toEqual(part(40, 50));
    // A row of one clip is that clip, either way round.
    expect(parts.find(row('e'))?.next).toEqual(part(40, 50));
    parts.settle(row('g'), part(80, 90));
    expect(parts.find(clip('g'))?.next).toEqual(part(80, 90));
  });

  it('is kept when a save of another event fails, and goes when its own event’s save offers no further part', () => {
    const parts = new PendingParts();
    parts.settle(row('a', 'b'), part(20, 30));
    // Another event's save, refused for good: that event has nothing pending, and the first keeps its part.
    parts.settle(clip('d'), null);
    expect(parts.find(row('a', 'b'))?.next).toEqual(part(20, 30));
    // Another event split too: both kept.
    parts.settle(clip('d'), part(60, 70));
    expect(parts.parts).toHaveLength(2);
    // The first event's part 2 saved and part 3 offered: one entry, the new part.
    parts.settle(row('a', 'b', 'c'), part(25, 30, 3));
    expect(parts.parts).toHaveLength(2);
    expect(parts.find(row('a'))?.next).toEqual(part(25, 30, 3));
    // Its last part saved: gone, the other kept.
    parts.settle(row('a', 'b', 'c'), null);
    expect(parts.find(row('a'))).toBeNull();
    expect(parts.find(clip('d'))?.next).toEqual(part(60, 70));
  });

  it('goes when it is let go (its toast closed), and only that one', () => {
    const parts = new PendingParts();
    parts.settle(row('a', 'b'), part(20, 30));
    parts.settle(clip('d'), part(60, 70));
    parts.drop(row('a', 'b', 'c'));
    expect(parts.find(row('a'))).toBeNull();
    expect(parts.find(clip('d'))).not.toBeNull();
  });

  it('is the camera’s: another camera’s event with the same incident IDs is not it, and switching back finds it', () => {
    const parts = new PendingParts();
    parts.settle(clip('a', 'cam-1'), part(20, 30));
    expect(parts.find(clip('a', 'cam-2'))).toBeNull();
    expect(parts.find(clip('a', 'cam-1'))?.next).toEqual(part(20, 30));
  });

  it('is the sign-in’s: the same store from any screen while it lasts (leaving the camera screen), none after it ends or for another', () => {
    expect(pendingPartsFor(null)).toBeNull();
    const first = signIn();
    const store = pendingPartsFor(first.events)!;
    store.settle(row('a', 'b'), part(20, 30));
    // The camera screen left and opened again: the same sign-in hands it the same parts.
    expect(pendingPartsFor(first.events)).toBe(store);
    expect(pendingPartsFor(first.events)!.find(row('a', 'b'))?.next).toEqual(part(20, 30));
    // A new sign-in (another person, or the same one again) starts with none.
    const second = signIn();
    expect(pendingPartsFor(second.events)).not.toBe(store);
    expect(pendingPartsFor(second.events)!.parts).toEqual([]);
    // The first sign-in ends (sign-out): its parts go, and nothing more is kept in it.
    first.end();
    expect(store.parts).toEqual([]);
    store.settle(row('a', 'b'), part(20, 30));
    expect(store.parts).toEqual([]);
  });

  it('keeps what started its event’s save, the control the toasts give the focus back to', () => {
    const parts = new PendingParts<string>();
    parts.settle(row('a', 'b'), part(20, 30), 'the header’s button');
    expect(parts.find(row('a', 'b'))?.opener).toBe('the header’s button');
    // Part 2 resumed from the menu offers part 3: still the opener of the save it continues.
    parts.settle(row('a', 'b'), part(25, 30, 3), 'the header’s button');
    expect(parts.find(row('a'))?.opener).toBe('the header’s button');
    // Started from the keyboard with no control focused: the screen (null).
    parts.settle(clip('d'), part(60, 70), null);
    expect(parts.find(clip('d'))?.opener).toBeNull();
  });

  it('tells its listeners when it changes', () => {
    const parts = new PendingParts();
    let told = 0;
    const stop = parts.subscribe(() => { told++; });
    parts.settle(row('a'), part(20, 30));
    parts.settle(clip('d'), null);
    parts.drop(row('a'));
    expect(told).toBe(2);
    stop();
    parts.settle(row('a'), part(20, 30));
    expect(told).toBe(2);
  });
});
