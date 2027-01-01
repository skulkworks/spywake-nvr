// The email when this server is down, in words: what it does, how each address stands, what is wrong. Plain TypeScript,
// tested without a browser. Our service sends the emails and has the last word on every address.
import { writable } from 'svelte/store';
import type { DownWatch, DownWatchAddress, PlusAccess } from '../../lib/sw/api';
import type { RowLine } from './lines';
import { NEEDS_PLUS } from './plus';

export const DOWN_WATCH_CAPABILITY = 'server.down_watch.v1';
/** What search needs beside the server's own capabilities: a server whose service sends these emails. */
export const DOWN_WATCH_OFFERED = 'down-watch.offered';
/** Whether there are such emails here: asked once when Settings opens. */
export const downWatchOffered = writable(false);
/** What the server last said, while the page that shows it is open. */
export const downWatch = writable<DownWatch | null>(null);

export const DOWN_WATCH_TITLE = 'Email when this server is down';
export const DOWN_WATCH_HELP = 'When this server hasn’t been heard from for 15 minutes, we write to up to three addresses, again while it stays away, and once when it is back. '
  + 'For this, our service stores the addresses and this server’s name. They are deleted when you switch it off.';
export const MOST_ADDRESSES = 3;
/** Before the first address is sent anywhere. */
export const FIRST_HELP = 'We send a link to this address. The emails come once it has been opened and confirmed.';
export const ANOTHER_HELP = 'It gets a link to confirm first.';
/** In the sheet that takes the key out. */
export const KEY_GOES_TEXT = 'Nobody gets an email any more when this server is down, and our service deletes the addresses.';

export type AddressStanding = { readonly tone: 'good' | 'slow' | 'bad' | null; readonly label: string; readonly help: string | null; readonly again: boolean };

export function addressStanding({ state }: DownWatchAddress): AddressStanding {
  switch (state) {
    case 'confirmed': return { tone: 'good', label: 'Confirmed', help: null, again: false };
    case 'waiting': return { tone: 'slow', label: 'Not confirmed', help: 'Waiting for the link in the email to be opened.', again: true };
    case 'not_sent': return { tone: 'bad', label: 'Not confirmed', help: 'The email with the link couldn’t be sent, or the link has run out.', again: true };
    // Our service hasn't said, or says something this page doesn't know.
    default: return { tone: null, label: '', help: null, again: false };
  }
}

/** What is wrong with it as a whole, under the switch. */
export function downWatchLine(watch: DownWatch, plus: PlusAccess | null): RowLine | null {
  if (watch.problem === 'switched_off') {
    return { tone: 'slow', text: 'This was switched off, because every address stopped the emails or Spywake+ had ended.' };
  }
  if (!watch.enabled) return null;
  if (watch.problem === 'needs_plus' || plus?.active === false) return { tone: 'slow', text: `${NEEDS_PLUS} Until then, no emails are sent.` };
  return watch.problem === 'unreachable' ? { tone: 'slow', text: 'Couldn’t reach our service just now. It is tried again by itself.' } : null;
}

/** Off can't become on without Spywake+. On can always become off. */
export const canSwitch = (watch: DownWatch, plus: PlusAccess | null): boolean => watch.enabled || plus?.active === true;

/** The address the field starts with: one it was on for before, or the signed-in person's own. */
export const suggested = (watch: DownWatch, own: string | undefined): string => watch.addresses[0]?.address ?? own ?? '';

/** After too many changes or emails, with the seconds the server said to wait. */
export function tooMany(seconds: number | undefined): string {
  const minutes = Math.max(1, Math.ceil((seconds ?? 3600) / 60));
  const [n, unit] = minutes < 60 ? [minutes, 'minute'] : [Math.ceil(minutes / 60), 'hour'];
  return `That was too often. Try again in ${n} ${unit}${n === 1 ? '' : 's'}.`;
}
