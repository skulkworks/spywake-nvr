// Watching from away in the apps, in words: the switch, how things
// stand, the devices that still have to come home once, and what a test found. Plain TypeScript, tested without a
// browser. The server says whether there is anything to offer (`offered`): until our relay runs, nothing here is shown.
import { writable } from 'svelte/store';
import type { PeerAccess, PeerDevice, PeerTestResult } from '../../lib/sw/api';
import type { RowLine } from './lines';
import { NEEDS_PLUS } from './plus';

export const AWAY_CAPABILITY = 'connection.peer.v1';
/** What search needs beside the server's own capabilities to find the switch: a server that offers it. */
export const AWAY_OFFERED = 'away.offered';
export const awayOffered = writable(false);

export const AWAY_TITLE = 'Watch from away in the apps';
export const AWAY_HELP = 'Your phone and Mac can reach this server from anywhere. No port is opened on your router. If they can’t connect directly, our relay passes the video on. It’s encrypted, so we can’t see it.';
export const AWAY_RESET_HELP = 'Makes a new key. Every device has to be opened at home once before it works from away again.';

type AwayStatus = { readonly tone: 'good' | 'slow' | 'bad' | 'quiet'; readonly label: string; readonly help: string | null };

/** How things stand. A state or problem this page doesn't know yet gets the general sentence. */
export function awayStatus({ state, problem }: Pick<PeerAccess, 'state' | 'problem'>): AwayStatus {
  switch (state) {
    case 'off':
      return problem === 'another_server'
        ? { tone: 'slow', label: 'Turned itself off', help: 'Another copy of this server took over. If this is the one you use, turn it on again here.' }
        : { tone: 'quiet', label: 'Off', help: null };
    case 'starting':
      return { tone: 'slow', label: 'Starting…', help: null };
    case 'ready':
      return { tone: 'good', label: 'Ready', help: null };
  }
  switch (problem) {
    case 'relay':
      return { tone: 'bad', label: 'Can’t reach the relay', help: 'Watching at home still works. The server keeps trying. If this lasts, check its internet connection.' };
    case 'name_service':
      return { tone: 'bad', label: 'Our service didn’t answer', help: 'The server needs it before it can use the relay. Watching at home still works. The server keeps trying.' };
    case 'needs_plus':
      return { tone: 'bad', label: 'Needs Spywake+', help: `${NEEDS_PLUS} Watching at home still works.` };
    case 'pass':
      return { tone: 'bad', label: 'The relay turned this server away', help: 'Watching at home still works. The server is asking for permission again.' };
    default:
      return { tone: 'bad', label: 'Not working', help: 'Watching at home still works. The server keeps trying.' };
  }
}

/** "3 of 4 devices are set up. Open Spywake at home once on Kitchen iPad." */
export function awayDevices(devices: readonly PeerDevice[]): string {
  const missing = devices.filter((device) => !device.set_up);
  const total = devices.length;
  if (!total) return 'No phone or Mac app is signed in to this server yet.';
  const count = missing.length
    ? `${total - missing.length} of ${total} ${total === 1 ? 'device is' : 'devices are'} set up.`
    : total === 1 ? 'Your device is set up.' : `All ${total} devices are set up.`;
  if (!missing.length) return count;
  const names = [...new Set(missing.map((device) => device.name))];
  const shown = names.length > 4 ? [...names.slice(0, 3), `${names.length - 3} others`] : names;
  const list = shown.length === 1 ? shown[0] : `${shown.slice(0, -1).join(', ')} and ${shown.at(-1)}`;
  return `${count} Open Spywake at home once on ${list}.`;
}

/** What a connection from the server to itself through the relay found. */
export function awayTestLine(result: PeerTestResult): RowLine {
  switch (result) {
    case 'ok':
      return { tone: 'info', text: 'Works. The server reached itself through the relay.' };
    case 'relay':
      return { tone: 'bad', text: 'Couldn’t connect to the relay. Check the server’s internet connection, or try again in a few minutes.' };
    case 'name_service':
      return { tone: 'bad', text: 'Couldn’t test it, because our service didn’t answer. Try again in a few minutes.' };
    case 'no_answer':
      return { tone: 'bad', text: 'The relay answered, but this server didn’t. Turn the switch off and on, then test again.' };
    default:
      return { tone: 'bad', text: 'The test didn’t work. Try again in a few minutes.' };
  }
}

/** Offered beside the code for a new device once per server in this browser, and not again. */
const offerKey = (installation: string) => `sw.away-offer.${installation}`;
export function takeAwayOffer(storage: () => Storage, installation: string): boolean {
  try {
    if (storage().getItem(offerKey(installation))) return false;
    storage().setItem(offerKey(installation), '1');
    return true;
  } catch {
    // Without a memory it would be offered every time.
    return false;
  }
}
