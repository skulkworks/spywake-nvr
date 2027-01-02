// The recorded sound of a camera (capability `media.sound.recorded`), in words and without a page: where there is some, when
// the speaker, the Save menu, the sheet that sends a clip and Settings offer it, and what each says. The apps have the same
// words and rules, and both hold `shared-fixtures/sound-recorded.json` in their tests.
import { writable, type Readable } from 'svelte/store';
import type { Profile, Range, SoundCoverage, SoundMode } from '../lib/sw/api';
import { actionKey, type Control, type Result } from '../lib/sw/control';

/** The server records the cameras' sound and plays it back (`/info`). */
export const RECORDED_SOUND_CAPABILITY = 'media.sound.recorded';

export const WITH_SOUND = 'With sound';
export const NO_SOUND_IN_CLIP = 'No sound was recorded here.';
/** At the end of what is said about a clip that was asked for with sound and came without. */
export const WITHOUT_SOUND = ' · without sound';
export const SEND_SOUND_NOTE = 'Check your local laws on recording before you share video or sound of other people.';
export const LINK_HAS_SOUND = 'With sound.';
export const ADDING_SOUND = 'If it has a microphone, it starts off. You can turn it on on the camera’s page.';
export const BACKUP_SOUND_TITLE = 'Include sound';
export const BACKUP_SOUND_HELP = 'Only cameras that record sound have any.';
export const DELETE_SOUND = {
  question: 'Delete the sound recorded so far?', text: 'The video stays.', confirm: 'Delete Sound', keep: 'Keep It',
  title: 'Recorded sound', help: 'Deleting it leaves the video as it is.', button: 'Delete Sound…', deleting: 'The sound is being deleted.',
} as const;

// --- Where there is some ---------------------------------------------------------------------------------------------

/** What is known of a moment: sound there, only elsewhere in what was loaded, none in all of it, or nothing yet (null). */
export type SoundHere = 'here' | 'elsewhere' | 'none' | null;

/** A moment this close to some counts as having it: a clip's sound starts a hair after its first picture. */
export const NEAR_US = 2_000_000;
const DAY_US = 86_400_000_000;
/** What was recorded this long ago may still be on its way into the answer. */
const LAG_US = 10_000_000;
/** How soon the same day is asked for again: for what was recorded since, or after no answer. */
const AGAIN_MS = 60_000;
/** Answers put together for one day, of up to 1,000 stretches each. */
const PAGES = 20;

type Day = { knownUs: number; ranges: readonly Range[]; askedMs: number; asking: boolean };

/**
 * Where one stream of a camera has recorded sound. Asked for a day at a time, once, when somebody looks there, and kept;
 * only the day that isn't over is asked for again, for what was recorded since.
 */
export class RecordedSound {
  private readonly days = new Map<number, Day>();
  private readonly changes = writable(0);
  private count = 0;
  /** Changes with each answer. */
  readonly version: Readable<number> = this.changes;

  constructor(private readonly ask: (range: Range) => Promise<Result<SoundCoverage>>, private readonly nowUs: () => number,
    private readonly nowMs: () => number = () => performance.now()) {}

  /** What a range needs is asked for, unless it is known or was just asked for. */
  want({ start_us, end_us }: Range) {
    const now = this.nowUs();
    for (let day = Math.floor(start_us / DAY_US); day * DAY_US < Math.min(end_us, now); day++) {
      const held = this.days.get(day) ?? { knownUs: day * DAY_US, ranges: [], askedMs: -Infinity, asking: false };
      const needUs = Math.min(end_us, (day + 1) * DAY_US, now);
      if (held.asking || held.knownUs >= needUs || this.nowMs() - held.askedMs < AGAIN_MS) continue;
      this.days.set(day, held);
      void this.load(day, held);
    }
  }

  private async load(day: number, held: Day) {
    held.asking = true;
    held.askedMs = this.nowMs();
    const now = this.nowUs(), end = Math.min((day + 1) * DAY_US, now);
    let from = held.knownUs;
    const found = held.ranges.filter((range) => range.start_us < from).map((range) => ({ ...range, end_us: Math.min(range.end_us, from) }));
    for (let page = 0; page < PAGES && from < end; page++) {
      const result = await this.ask({ start_us: Math.floor(from), end_us: Math.ceil(end) });
      // Deleted meanwhile (`forget`).
      if (this.days.get(day) !== held) return;
      if (!result.ok) break;
      const { ranges, truncated } = result.value;
      found.push(...ranges);
      from = truncated && ranges.length ? ranges.at(-1)!.end_us : end;
    }
    held.asking = false;
    held.ranges = found;
    held.knownUs = Math.max(held.knownUs, Math.min(from, now - LAG_US));
    this.tell();
  }

  private tell() { this.changes.set(++this.count); }

  /** Everything known is let go of: some of it was deleted. */
  forget() {
    this.days.clear();
    this.tell();
  }

  at(us: number): SoundHere {
    const day = Math.floor(us / DAY_US);
    const near = [day - 1, day, day + 1].some((each) => this.days.get(each)?.ranges.some((range) => us > range.start_us - NEAR_US && us < range.end_us + NEAR_US));
    if (near) return 'here';
    if (us >= (this.days.get(day)?.knownUs ?? -Infinity)) return null;
    return [...this.days.values()].some(({ ranges }) => ranges.length) ? 'elsewhere' : 'none';
  }

  /** Whether there is some in a range, or null where that isn't known of all of it. */
  within({ start_us, end_us }: Range): boolean | null {
    let known = true;
    for (let day = Math.floor(start_us / DAY_US); day * DAY_US < end_us; day++) {
      const held = this.days.get(day);
      if (held?.ranges.some((range) => range.start_us < end_us && range.end_us > start_us)) return true;
      if (!held || held.knownUs < Math.min(end_us, (day + 1) * DAY_US)) known = false;
    }
    return known ? false : null;
  }
}

const KEPT = new WeakMap<object, Map<string, RecordedSound>>();

/** The one for a camera's stream, shared by everything on the page that asks about it. */
export function soundsOf(session: { readonly client: Pick<Control, 'soundCoverage'>; serverNowUs(): number }, cameraId: string, stream: Profile): RecordedSound {
  let kept = KEPT.get(session.client);
  if (!kept) KEPT.set(session.client, kept = new Map());
  const key = `${cameraId}/${stream}`;
  let sounds = kept.get(key);
  if (!sounds) kept.set(key, sounds = new RecordedSound((range) => session.client.soundCoverage(cameraId, { stream, ...range }), () => session.serverNowUs()));
  return sounds;
}

/** What is known of a camera's sound is let go of. */
function forgetSounds(client: object, cameraId: string) {
  for (const stream of ['main', 'sub']) KEPT.get(client)?.get(`${cameraId}/${stream}`)?.forget();
}

// --- What is offered -------------------------------------------------------------------------------------------------

/** What is known of several ranges together: whether any has sound, and whether that is known. */
export function someIn(sounds: RecordedSound | null, ranges: readonly Range[]): { readonly known: boolean; readonly some: boolean } {
  const found = ranges.map((range) => sounds?.within(range) ?? null);
  const some = found.includes(true);
  return { some, known: some || (found.length > 0 && !found.includes(null)) };
}

/** "With sound" in the Save menu, and whether a clip is asked for with it. `may`: the server can and this person may hear it. */
export function saveSound({ may, known, some, chosen }: { may: boolean; known: boolean; some: boolean; chosen: boolean }): { readonly shown: boolean; readonly asks: boolean } {
  return { shown: may && some, asks: may && chosen && (some || !known) };
}

/** What the Save menu says in its place: the camera records its sound, and what can be saved has none. */
export const nothingToSave = ({ setting, may, known, some }: { setting: string | null | undefined; may: boolean; known: boolean; some: boolean }): string | null =>
  (setting === 'recorded' && may && known && !some ? NO_SOUND_IN_CLIP : null);

/** Where "With sound" starts when a clip is sent: as the camera's microphone is set now, whatever sound the clip has. */
export const sendStarts = (setting: string | null | undefined): boolean => setting === 'recorded';

/** "With sound" where a clip is sent: shown, and working for the clip that is chosen. */
export function sendSound({ may, someInAny, someInChosen, on }: { may: boolean; someInAny: boolean; someInChosen: boolean; on: boolean }): { readonly shown: boolean; readonly works: boolean; readonly sends: boolean } {
  const shown = may && someInAny, works = shown && someInChosen;
  return { shown, works, sends: works && on };
}

/** The line where a camera is added. `microphone`: whether it has one, null where that isn't known. */
export const addingLine = (recorded: boolean, microphone: boolean | null = null): string | null => (recorded && microphone !== false ? ADDING_SOUND : null);

/** Whether what was recorded so far is asked about once the setting has changed. */
export const asksToDelete = (from: SoundMode, to: SoundMode, some: boolean): boolean => from === 'recorded' && to !== 'recorded' && some;

// --- All of a camera's ------------------------------------------------------------------------------------------------

/** The most that is asked about at a time. */
const WEEK_US = 7 * DAY_US;

/** Whether a camera has any recorded sound, the newest looked for first; null where the server didn't say. `oldest`: each stream's oldest footage. */
export async function anySound(client: Pick<Control, 'soundCoverage'>, cameraId: string, oldest: Readonly<Partial<Record<Profile, number | null>>>, untilUs: number, signal?: AbortSignal): Promise<boolean | null> {
  const from = Math.min(...Object.values(oldest).filter((us) => us != null));
  for (let end = Math.floor(untilUs); end > from; end -= WEEK_US) {
    for (const stream of ['main', 'sub'] as const) {
      const first = oldest[stream];
      if (first == null || first >= end) continue;
      const result = await client.soundCoverage(cameraId, { stream, start_us: Math.max(Math.floor(first), end - WEEK_US), end_us: end }, signal);
      if (signal?.aborted || !result.ok) return null;
      if (result.value.ranges.length) return true;
    }
  }
  return false;
}

/** Deletes it. It goes on in the background on the server: `anySound` says when it is gone. */
export async function deleteSound(client: Pick<Control, 'deleteSound'>, cameraId: string, key = actionKey()): Promise<Result<void>> {
  const result = await client.deleteSound(cameraId, key);
  if (result.ok) forgetSounds(client, cameraId);
  return result;
}
