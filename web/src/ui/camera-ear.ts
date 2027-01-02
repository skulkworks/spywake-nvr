// Whether the person has turned a camera's sound on, and which picture it comes from. A camera's screen has one of its own,
// off at every opening. The Events screen has one for its player, so the choice stays from one event to the next, also to
// another camera's, until the player is closed.
import { writable, type Readable } from 'svelte/store';
import { HeardCamera, hearing, type Heard, type Hearing, type SoundEnded } from '../lib/sw/hearing';

export class CameraEar {
  private readonly heard = new HeardCamera();
  private readonly chosen = writable(false);
  private now = false;
  private source: Heard | null = null;
  readonly on: Readable<boolean> = this.chosen;

  constructor(private readonly speaker: Pick<Hearing, 'start' | 'stop'> = hearing) {}

  private set(on: boolean) {
    this.now = on;
    this.chosen.set(on);
  }

  /** On a person's press. `ended` is told when it goes off by itself. */
  turn(on: boolean, ended: (why: SoundEnded) => void = () => {}) {
    if (on === this.now) return;
    this.set(on);
    if (!on) this.speaker.stop(this.heard);
    else void this.speaker.start(this.heard, (why) => { this.set(false); ended(why); });
  }

  /** The picture on the screen that may be heard, or null for none: the choice stays, and is silent. */
  from(source: Heard | null) {
    this.source = source;
    this.heard.from(source);
  }

  /** `source` went, unless something else has taken its place already. */
  leave(source: Heard | null) { if (this.source === source) this.from(null); }
}
