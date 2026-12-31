// A camera's speaker in Settings: whether there is anything to choose, why it can't be talked through or
// was turned off, and the log's words. The apps have the same, and both read `shared-fixtures/talk.json`.
import type { SpeakerHealth, SpeakerMode, Talk } from '../../lib/sw/api';

export const SPEAKER_CHOICES: readonly { readonly value: SpeakerMode; readonly label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'on', label: 'On' },
];
/** On unless somebody, or the server, said Off. */
export const speakerMode = (mode: string | null | undefined): SpeakerMode => (mode === 'off' ? 'off' : 'on');
export const speakerLabel = (mode: string | null | undefined): string => (speakerMode(mode) === 'off' ? 'Off' : 'On');

export const SPEAKER_HELP: Readonly<Record<SpeakerMode, string>> = {
  on: 'Talk through the camera while you hold a button. A short tone sounds at the camera first.',
  off: 'Nobody can talk through this camera while this is off.',
};

export const CHECK_AGAIN = 'Check Again';
export const SPEAKER_CHECKING = 'Asking the camera…';
export const SPEAKER_NOT_REACHED = 'The camera didn’t answer. Check that it is on, then check again.';
export const SPEAKER_CHECK_FAILED = 'The server didn’t answer, so the camera wasn’t asked.';
export const WHO_TALKS = { title: 'Who can talk', help: 'Admins, and the people you allow. Hearing a camera doesn’t include talking.' };
export const LAST_TALKED = {
  title: 'Last talked', help: 'Who, when and for how long. What was said is never kept.', nobody: 'Nobody yet', heading: 'Who talked here', note: 'The last 90 days.',
};
export const TALKING_NOW = 'Talking now';

/**
 * The Speaker row: something to choose (`choice`), or only words where the camera can't be talked through; null for no row,
 * where the camera has no speaker or was never asked. `asked`: Check Again was pressed on this page, so the row stays to say
 * what came of it.
 */
export function speakerRow({ speaker, live, asked }: { speaker: SpeakerHealth | null | undefined; live: boolean; asked: boolean }): { readonly kind: 'choice' | 'words'; readonly line: string | null } | null {
  if (!speaker) return null;
  const words = (line: string) => ({ kind: 'words', line }) as const;
  switch (speaker.state) {
    case 'yes':
      return { kind: 'choice', line: speaker.turned_off
        ? 'Spywake turned this off, because this camera’s recording broke off twice when somebody began to talk. Turn it on to try again.' : null };
    case 'no':
      return asked ? words('This camera has no speaker.') : null;
    case 'unsupported':
      return words(speaker.reason === 'format'
        ? `This camera has a speaker, but takes only sound that this server can’t make${speaker.offered?.length ? ` (${speaker.offered.join(', ')})` : ''}.`
        : 'This camera has a speaker, but offers no way to talk to it. Some cameras offer it only while their microphone is on in their own settings.');
    case 'refused':
      return words('This camera refused its login when it was asked about its speaker.');
    default:
      return live || asked ? words('This camera hasn’t said yet whether it has a speaker.') : null;
  }
}

/** How long a talk was. `now`: it goes on. */
export function lasted(durationUs: number | null | undefined, now = false): string {
  if (now) return TALKING_NOW;
  if (durationUs === null || durationUs === undefined) return 'Length not known';
  return `${Math.max(1, Math.round(durationUs / 1e6))} s`;
}

/** The same talk as the one the mirror says goes on now. */
export const goesOn = (talk: Talk, talking: { readonly since_us: number } | null | undefined): boolean =>
  talk.duration_us == null && !!talking && Math.abs(talk.at_us - talking.since_us) < 1e6;
