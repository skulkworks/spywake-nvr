// The speaker button over an open camera, and who may hear a camera: plain rules, the same
// as the apps' (`CameraSound.swift`), with the same words.
import type { Profile, Session, StreamHealth } from '../lib/sw/api';
import type { SoundFault } from '../lib/sw/sound-feed';
import type { SoundHere } from './recorded-sound';

/** The server can take a camera's sound (`/info`). */
export const SOUND_CAPABILITY = 'media.sound';

/** Whether this person may hear the camera, live or recorded: seeing that doesn't include it. An admin may hear every one. */
export function hearingAllowed(session: Pick<Session, 'role' | 'grants'> | null, cameraId: string, ready = true, what: 'live' | 'playback' = 'live'): boolean {
  if (!session || !ready) return false;
  if (session.role === 'admin') return true;
  return session.grants.some((grant) => grant.camera_id === cameraId && grant.sound === true && grant[what]);
}

/** `why`: what keeps the sound from being heard, as a sentence; null when the button works. */
export type SoundButton = { readonly on: boolean; readonly why: string | null };

export const NOT_RECORDED = 'No sound was recorded here';
export const NORMAL_SPEED = 'Sound plays at normal speed';

/** A camera's sound Spywake can't play, by the camera's name for it. */
export function unsupportedSound(offered: string | null | undefined): string {
  return `This camera’s sound is in a format Spywake can’t play${offered ? ` (${offered})` : ''}. Choose AAC or G.711 in the camera’s own settings.`;
}

/** Whether a stream has sound that can be played, by its health: null while the camera hasn't been reached yet. */
export function streamHeard(sound: StreamHealth['sound']): boolean | null {
  if (!sound || sound.state === 'unknown') return null;
  return sound.state === 'ok' || sound.state === 'waiting';
}

/** What the browser lacks: Safari before 26 has no decoder for anything but G.711. */
export function silentBrowser(offered: string | null | undefined, { decoder, safari }: { decoder: boolean; safari: boolean }): string | null {
  if (decoder || offered === 'G.711') return null;
  return safari ? 'Update Safari to hear sound' : 'This browser can’t play sound';
}

/** Why it went off by itself, for the note over the picture; null when nothing need be said. */
export function faultWords(fault: SoundFault | { code: string }): string | null {
  if (typeof fault === 'string') return 'This browser can’t play this camera’s sound';
  // Withdrawn, or turned off in the camera's settings: the button goes with it.
  return fault.code === 'forbidden' || fault.code === 'unsupported_feature' ? null : 'The sound isn’t available right now';
}

/**
 * The button, or null for none: the camera has no sound to play, it is off in Settings, this person may not hear it, or the
 * server is an older one. While that isn't known yet it is `room`: an empty place, so that no other button moves when it
 * comes. `on` is the person's choice, which is kept while the button is greyed. Over a recording what counts is the sound that
 * was recorded (`here`), whatever the camera does now; `recorded`: the server has any, `normal`: it plays at 1×.
 */
export function soundButton({ capability, recorded = false, sound, allowed, live, normal = true, here = null, on, streams, profile, decoder, safari }: {
  capability: boolean; recorded?: boolean; sound: string | null | undefined; allowed: boolean; live: boolean; normal?: boolean; here?: SoundHere; on: boolean;
  streams: Record<Profile, StreamHealth> | undefined; profile: Profile | null; decoder: boolean; safari: boolean;
}): SoundButton | 'room' | null {
  if (!capability || !allowed) return null;
  const heard = streams?.[profile ?? 'main']?.sound, has = streamHeard(heard);
  const kept = !live && recorded && (here === 'here' || here === 'elsewhere');
  if (!kept) {
    if (!sound || sound === 'off' || has === false) return null;
    if (has === null && !on) return 'room';
  }
  const browser = silentBrowser(heard?.offered, { decoder, safari });
  const why = live ? browser
    : !recorded || here === 'elsewhere' || here === 'none' ? NOT_RECORDED
      : browser ?? (normal ? null : NORMAL_SPEED);
  return { on: on && why === null, why };
}
