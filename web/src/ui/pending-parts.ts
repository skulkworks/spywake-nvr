// A later part of an event still to be saved (Save event): the rest after a format change, which waits for the
// part before it to download. Kept per sign-in, outside any screen, by the event that started it. Plain TypeScript.
import type { EventPart } from './camera-save';
import type { SessionEvents } from './session';

/**
 * The event a save was started on: a camera's row by its incidents' IDs, or a clip on its own by its ID. A row is the
 * same event while the row now shown holds one of those incidents (it closed, or gained a clip, since); a clip is the
 * same clip. A clip is not the row it belongs to, but a row of one clip is that clip.
 */
export type PartSubject = { readonly cameraId: string; readonly kind: 'row' | 'clip'; readonly ids: readonly string[] };

/**
 * A later part to save, with its range as first offered, for the event that started it; `opener`, the control that
 * started that save (null: the screen), where the focus goes back to from the toast of any of its parts, however the
 * part is asked for.
 */
export type PendingPart<Opener = HTMLElement | null> = { readonly subject: PartSubject; readonly next: EventPart; readonly opener: Opener | null };

function sameEvent(kept: PartSubject, now: PartSubject): boolean {
  if (kept.cameraId !== now.cameraId) return false;
  if (kept.kind === now.kind) return now.ids.some((id) => kept.ids.includes(id));
  // A row of one clip is that clip.
  return kept.ids.length === 1 && now.ids.length === 1 && kept.ids[0] === now.ids[0];
}

/**
 * The later parts still to be saved, one for each event at most. A part stays through anything
 * the screens do meanwhile: its event closing or gaining a clip, another event picked, a save of another event that
 * fails, another camera, another screen. It goes when its own event's save offers no further part (the last part
 * saved, or a refusal that will not pass), when it is let go (its toast closed), and with the sign-in.
 */
export class PendingParts<Opener = HTMLElement> {
  private list: readonly PendingPart<Opener>[] = [];
  private readonly listeners = new Set<() => void>();
  private disposed = false;

  /** Every part still to be saved, the latest last. */
  get parts(): readonly PendingPart<Opener>[] {
    return this.list;
  }

  /** The part still to be saved for this event, or null. */
  find(subject: PartSubject): PendingPart<Opener> | null {
    return this.list.find((pending) => sameEvent(pending.subject, subject)) ?? null;
  }

  /** A save of `subject`, started from `opener`, has answered: its next part is kept (in place of any before it), or none is. */
  settle(subject: PartSubject, next: EventPart | null, opener: Opener | null = null): void {
    if (this.disposed) return;
    const others = this.list.filter((pending) => !sameEvent(pending.subject, subject));
    if (!next && others.length === this.list.length) return;
    this.list = next ? [...others, { subject, next, opener }] : others;
    this.changed();
  }

  /** Lets the event's part go (the person closed its toast). */
  drop(subject: PartSubject): void {
    this.settle(subject, null);
  }

  /** Calls `listener` after every change. Returns the unsubscribe function. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** The sign-in ended: nothing is kept, now or later. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    const had = this.list.length > 0;
    this.list = [];
    if (had) this.changed();
    this.listeners.clear();
  }

  private changed() {
    for (const listener of [...this.listeners]) listener();
  }
}

const stores = new WeakMap<SessionEvents, PendingParts>();

/** This sign-in's parts still to be saved, made on first use and ended with it; none without a sign-in's events. */
export function pendingPartsFor(events: SessionEvents | null): PendingParts | null {
  if (!events) return null;
  let store = stores.get(events);
  if (!store) {
    store = events.own(new PendingParts());
    stores.set(events, store);
  }
  return store;
}
