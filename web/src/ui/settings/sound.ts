// A camera's microphone in Settings: the choices, their help, and what an owner should know first.
import type { SoundMode, StreamHealth } from '../../lib/sw/api';
import { unsupportedSound } from '../camera-sound';

const SOUND_CHOICES: readonly { readonly value: SoundMode; readonly label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'live', label: 'Live only' },
  { value: 'recorded', label: 'Live and recorded' },
];
/** The choices there are: a server that can't record sound has two. */
export const soundChoices = (records: boolean) => SOUND_CHOICES.filter(({ value }) => records || value !== 'recorded');
/** Live only unless somebody said otherwise, in a word this page knows. */
export const soundMode = (mode: string | null | undefined): SoundMode => (mode === 'off' || mode === 'recorded' ? mode : 'live');
export const soundLabel = (mode: string | null | undefined): string => SOUND_CHOICES.find(({ value }) => value === soundMode(mode))!.label;

export const SOUND_HELP: Readonly<Record<SoundMode, string>> = {
  off: 'Nothing is taken from the camera’s microphone while this is off.',
  live: 'You can listen live, but no sound is recorded. A camera always opens muted.',
  recorded: 'The sound is recorded with the video and kept as long as the video is. A camera always opens muted.',
};

/** The same where the camera says it has sound. */
export const SOUND_OFF_OFFERED = 'This camera has a microphone. Nothing is taken from it while this is off.';

/** A camera that was asked and has none: there is nothing to choose. */
export const NO_MICROPHONE = 'This camera has no microphone, or it is turned off in the camera’s own settings.';
export function withoutMicrophone(streams: { readonly main?: Pick<StreamHealth, 'sound'>; readonly sub?: Pick<StreamHealth, 'sound'> } | undefined): boolean {
  const states = [streams?.main?.sound?.state, streams?.sub?.sound?.state].filter((state) => state !== undefined && state !== 'unknown');
  return states.length > 0 && states.every((state) => state === 'none');
}

/** Why there is nothing to hear although it is on, or null. */
export function soundTrouble(sound: StreamHealth['sound']): string | null {
  if (sound?.state === 'unsupported') return unsupportedSound(sound.offered);
  if (sound?.state === 'refused') return 'This camera isn’t giving its sound, so Spywake takes only its picture. Turn this off and on to try again now.';
  return null;
}

export const SOUND_WARNING = 'Listening to people, or recording what they say, is judged far more strictly than filming them. In some places it is a crime unless they agree. Check the rules where you live, and tell people the camera can hear them.';

type Link = { readonly text: string; readonly href: string };
/** What the law says in a few places, with where it says so (the plan's "Law and respect"). */
export const SOUND_FACTS: readonly { readonly place: string; readonly parts: readonly (string | Link)[] }[] = [
  { place: 'United Kingdom.', parts: [
    'The regulator’s advice for organisations says sound is more intrusive than pictures, needs much greater justification, and ',
    { text: 'should be off by default', href: 'https://ico.org.uk/for-organisations/uk-gdpr-guidance-and-resources/cctv-and-video-surveillance/guidance-on-video-surveillance-including-cctv/how-can-we-comply-with-the-data-protection-principles-when-using-surveillance-systems' },
    '. At home, once a camera takes in ',
    { text: 'images or voices beyond your own property', href: 'https://ico.org.uk/for-the-public/home-cctv-systems' },
    ', data protection law applies: have a reason, put up a sign, don’t take more than you need, delete it, and give people their recordings if they ask.',
  ] },
  { place: 'United States.', parts: [
    'Federal law covers ',
    { text: 'talk that people have reason to think is private', href: 'https://www.law.cornell.edu/uscode/text/18/2510' },
    ', and allows recording ',
    { text: 'if one of those talking agrees', href: 'https://www.law.cornell.edu/uscode/text/18/2511' },
    '. An owner who isn’t in the conversation isn’t one of them. About a dozen states, California, Florida, Illinois, Pennsylvania and Washington among them, want everybody’s consent. ',
    { text: 'This guide', href: 'https://www.rcfp.org/reporters-recording-guide/' },
    ' goes state by state.',
  ] },
  { place: 'Germany.', parts: [
    'Recording what somebody says privately without permission is ',
    { text: 'a crime with up to three years in prison', href: 'https://www.gesetze-im-internet.de/stgb/__201.html' },
    '. So is listening in on it with a device, and passing a recording on.',
  ] },
  { place: 'Listening live isn’t harmless either.', parts: ['That is why Off means nothing is taken from the camera.'] },
];
