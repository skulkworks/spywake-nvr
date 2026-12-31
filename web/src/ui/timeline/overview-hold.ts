// The all-cameras timeline holds its requests while the grants may be changing: from the start of a mirror reset (the
// server resets the mirror when a person's grants change) until the session says a read of /session for that reset
// has succeeded (`SessionStore.grants`). Held, the coverage loader asks nothing and the activity query names no
// camera, so no request names a camera this person may no longer play back, which would make the server refuse the
// whole request. The subscription is synchronous, so the hold is in place before the reset's new snapshot reaches the
// incident loaders, and a sheet opened while a reset is under way starts held. Plain TypeScript with no Svelte.
import type { Readable } from 'svelte/store';
import type { GrantsState } from '../session';

export class OverviewHold {
  private heldValue = false;
  private readonly unsubscribe: () => void;

  /** `hold` runs when the grants stop being known (at once if they are not now); `resume` once they are again. */
  constructor(grants: Readable<GrantsState>, on: { hold(): void; resume(): void }) {
    this.unsubscribe = grants.subscribe((state) => {
      if (!state.ready) {
        if (this.heldValue) return;
        this.heldValue = true;
        on.hold();
      } else if (this.heldValue) {
        this.heldValue = false;
        on.resume();
      }
    });
  }

  get held(): boolean {
    return this.heldValue;
  }

  dispose(): void {
    this.unsubscribe();
  }
}
