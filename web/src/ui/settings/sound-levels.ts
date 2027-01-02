// A camera's own sound settings (capability `cameras.sound_levels`): which sliders its page in Settings and the panel
// beside its speaker button show, and what one slider does. The camera holds the values. Nothing is mirrored: they are
// read when the page or the panel opens. The apps have the same words and rules (`SoundLevels.swift`), and both read
// `shared-fixtures/sound-levels.json` in their tests.
import type { SoundLevels } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { SAVING, type RowLine } from './lines';

export const SOUND_LEVELS_CAPABILITY = 'cameras.sound_levels';

export type LevelKey = keyof SoundLevels;
export type LevelRow = { readonly key: LevelKey; readonly title: string; readonly help: string };

const ROWS: readonly LevelRow[] = [
  { key: 'microphone', title: 'Microphone volume', help: 'How loud this camera’s microphone is, for everyone who listens.' },
  { key: 'noise_reduction', title: 'Noise reduction', help: 'Takes hiss out of the microphone’s sound. Lower lets faint sounds through, with more hiss. 0 is off.' },
  { key: 'speaker', title: 'Speaker volume', help: 'How loud this camera’s own speaker is.' },
];

/** A slider for each value the camera answered with, and none for any other. */
export function levelRows(levels: SoundLevels | null): readonly (LevelRow & { readonly value: number })[] {
  return ROWS.flatMap((row) => {
    const value = levels?.[row.key];
    return typeof value === 'number' ? [{ ...row, value }] : [];
  });
}

/** The arrow beside the speaker button, for a screen reader; and in what it opens, over the camera's own settings. */
export const LEVELS_ARROW = 'Sound levels';
export const LEVELS_HEADING = 'On the camera, for everyone';
export const LEVELS_ASKING = 'Asking the camera…';
export const OWN_VOLUME = 'Volume';

/** What the panel holds for this person: how loud this device plays, where it has that of its own, then live the camera's. No row, no arrow. */
export function panelRows({ ownVolume, admin, capability, live = true, levels }: {
  ownVolume: boolean; admin: boolean; capability: boolean; live?: boolean; levels: SoundLevels | null;
}): readonly ('volume' | LevelKey)[] {
  return [...(ownVolume ? ['volume' as const] : []), ...(admin && capability && live ? levelRows(levels).map((row) => row.key) : [])];
}

/**
 * Whether the arrow stands beside the speaker. On a computer always, also with the sound off: it left a gap there
 * (2026-12-29). Elsewhere it comes with the sound, and stays while it is open.
 */
export const hasArrow = (rows: readonly string[], { on, open }: { on: boolean; open: boolean }) =>
  rows.includes('volume') || (rows.length > 0 && (on || open));

export type LevelView = { readonly value: number; readonly line: RowLine | null };

const NOT_REACHED = 'The server didn’t answer, so this may not have changed.';

/**
 * One slider. It follows the finger, sends once when it is let go, and then shows what the camera has. Let go again
 * while a change is on its way, it sends the last place it was left at after that one.
 */
export class LevelSlider {
  /** What the camera had when it last said. */
  #known: number;
  #value: number;
  #held = false;
  #sending = false;
  #next: number | null = null;
  readonly #key: LevelKey;
  readonly #send: (change: SoundLevels) => Promise<Result<SoundLevels>>;
  readonly #read: () => Promise<Result<SoundLevels>>;
  readonly #show: (view: LevelView) => void;

  constructor(row: { readonly key: LevelKey; readonly value: number }, wire: Wire & { readonly show: (view: LevelView) => void }) {
    this.#key = row.key;
    this.#known = this.#value = row.value;
    this.#send = wire.send;
    this.#read = wire.read;
    this.#show = wire.show;
  }

  /** Read from the camera again: shown, unless a person is moving it or a change of theirs is on its way. */
  refresh(value: number) {
    if (this.#sending || (this.#held && this.#value !== this.#known)) return;
    this.#held = false;
    this.#known = this.#value = value;
    this.#show({ value, line: null });
  }

  /** The slider's own events: `input` while it moves, `change` when it is let go. */
  readonly on = {
    oninput: (event: { readonly currentTarget: { readonly value: string } }) => {
      this.#held = true;
      this.#value = Number(event.currentTarget.value);
      this.#show({ value: this.#value, line: this.#sending ? { tone: 'info', text: SAVING } : null });
    },
    onchange: (event: { readonly currentTarget: { readonly value: string } }) => {
      this.#held = false;
      this.#next = this.#value = Number(event.currentTarget.value);
      if (!this.#sending) void this.#save();
    },
  };

  async #save() {
    this.#sending = true;
    let line: RowLine | null = null;
    while (this.#next !== null) {
      const wanted = this.#next;
      this.#next = null;
      line = null;
      if (wanted === this.#known) continue;
      this.#show({ value: this.#value, line: { tone: 'info', text: SAVING } });
      line = await this.#set(wanted);
    }
    this.#sending = false;
    if (!this.#held) this.#value = this.#known;
    this.#show({ value: this.#value, line });
  }

  /** Sends `wanted` and learns what the camera has then. The line says why, when that isn't `wanted`. */
  async #set(wanted: number): Promise<RowLine | null> {
    const sent = await this.#send({ [this.#key]: wanted });
    if (sent.ok) {
      this.#known = sent.value[this.#key] ?? this.#known;
      return this.#known === wanted ? null : { tone: 'slow', text: `The camera set this to ${this.#known} instead of ${wanted}.` };
    }
    if (sent.kind === 'api' && sent.code === 'camera_refused') {
      return { tone: 'bad', text: `The camera didn’t accept this, so it is still ${this.#known}.` };
    }
    // It may have been made all the same: ask the camera.
    const now = await this.#read();
    const value = now.ok ? now.value[this.#key] : undefined;
    if (typeof value === 'number') {
      this.#known = value;
      if (value === wanted) return null;
    }
    const why = sent.kind === 'api' && sent.code === 'camera_unavailable' ? `${sent.error.message} This may not have changed.` : NOT_REACHED;
    return { tone: 'bad', text: typeof value === 'number' ? `This couldn’t be changed, so it is still ${value}.` : why };
  }
}

export type LevelItem = { readonly row: LevelRow; readonly view: LevelView; readonly on: LevelSlider['on'] };

type Wire = {
  readonly send: (change: SoundLevels) => Promise<Result<SoundLevels>>;
  readonly read: () => Promise<Result<SoundLevels>>;
};

/** One camera's sliders, as it answers for them. `show` is given all of them at every change. */
export class CameraLevels {
  #sliders: { readonly row: LevelRow; readonly slider: LevelSlider; view: LevelView }[] = [];
  readonly #wire: Wire;
  readonly #show: (items: readonly LevelItem[]) => void;

  constructor(wire: Wire & { readonly show: (items: readonly LevelItem[]) => void }) {
    this.#wire = wire;
    this.#show = wire.show;
  }

  /** Asks the camera. One that doesn't answer now keeps the sliders it had. */
  async load() {
    const answer = await this.#wire.read();
    if (!answer.ok) return;
    this.#sliders = levelRows(answer.value).map((row) => {
      const had = this.#sliders.find((each) => each.row.key === row.key);
      if (had) {
        had.slider.refresh(row.value);
        return had;
      }
      const made = {
        row, view: { value: row.value, line: null } as LevelView,
        slider: new LevelSlider(row, { ...this.#wire, show: (view) => { made.view = view; this.#tell(); } }),
      };
      return made;
    });
    this.#tell();
  }

  #tell() {
    this.#show(this.#sliders.map(({ row, view, slider }) => ({ row, view, on: slider.on })));
  }
}

/** A level as it is said: 0 turns noise reduction off. */
export const levelText = (key: LevelKey, value: number): string => (key === 'noise_reduction' && value === 0 ? 'Off' : String(value));
