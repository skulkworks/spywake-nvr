// A spywake.me name of one's own, in words: how far it is, when it stops, what can be typed. Plain TypeScript, tested
// without a browser. The names service decides everything; the server passes on what it said.
import { writable } from 'svelte/store';
import type { OwnName, OwnNameCheck, OwnNameReason, OwnNameState, PlusAccess } from '../../lib/sw/api';
import type { RowLine } from './lines';

export const OWN_NAME_CAPABILITY = 'server.own_name.v1';
/** What search needs beside the server's own capabilities: a server whose service has names to choose. */
export const OWN_NAME_OFFERED = 'own-name.offered';
/** Whether there are such names here: asked once when Settings opens. */
export const ownNameOffered = writable(false);
/** What the server last said, while a page that shows it is open. */
export const ownName = writable<OwnName | null>(null);

export const OWN_NAME_TITLE = 'Your own name';
export const OWN_NAME_HELP = 'An address that is easy to remember, such as birchwood.spywake.me. The automatic address keeps working beside it.';
export const OWN_NAME_PLUS = 'A name of your own is part of Spywake+.';
export const CHOOSING_NEEDS_PLUS = 'Choosing a name needs Spywake+ on this server.';

const DOMAIN = '.spywake.me';
/** The name as people type it into a browser, without the port. */
export const full = (name: string): string => name + DOMAIN;
const AUTOMATIC = 'The automatic address works all the while.';
const KEPT_90 = 'It is kept for you for 90 days. After that, anybody can have it.';

/** Whether there is anything to show, and what: names, or the way to Spywake+. */
export function ownNameShown(own: OwnName | null, plus: PlusAccess | null): 'names' | 'needs-plus' | null {
  if (!own?.offered) return null;
  if (own.name !== undefined || own.kept.length || plus?.active) return 'names';
  return plus?.offered ? 'needs-plus' : null;
}

type Standing = { readonly tone: 'good' | 'slow' | 'bad'; readonly label: string; readonly help: string | null };

const STATES: Record<Exclude<OwnNameState, 'stopped'>, Standing> = {
  dns: { tone: 'slow', label: 'Setting up', help: `The name is being entered in the internet’s address book (DNS). That takes a minute or two. ${AUTOMATIC}` },
  dns_failed: { tone: 'slow', label: 'Trying again', help: `The name couldn’t be entered in the internet’s address book (DNS) yet. It is tried again by itself. ${AUTOMATIC}` },
  certificate: { tone: 'slow', label: 'Getting a certificate', help: `That takes about two minutes. ${AUTOMATIC}` },
  certificate_failed: { tone: 'bad', label: 'No certificate', help: `The certificate for this name couldn’t be issued. It is tried again by itself. ${AUTOMATIC}` },
  certificate_limit: { tone: 'slow', label: 'Waiting for a certificate', help: `Too many certificates were given out for spywake.me this week. It is tried again by itself, and can take a few days. ${AUTOMATIC}` },
  ready: { tone: 'good', label: 'Working', help: null },
};

/** How the name stands, or null without one. */
export function ownNameStanding(own: OwnName): Standing | null {
  if (own.name === undefined) return null;
  if (own.state === 'stopped') return { tone: 'bad', label: 'Stopped', help: null };
  // The old certificate is still good.
  if (own.state === 'certificate_failed' && own.url !== undefined) {
    return { tone: 'slow', label: 'Renewal failed', help: 'The certificate for this name couldn’t be renewed yet. It is tried again by itself. The name works in the meantime.' };
  }
  // One this page doesn't know yet is on its way too.
  return (own.state && STATES[own.state]) || STATES.dns;
}

/** What the end of the subscription does to the name, once it has ended. `day` writes a date as the page does. */
export function ownNameEnd(own: OwnName, day: (us: number) => string): string | null {
  const kept = own.kept_until_us === undefined ? '' : ` It is kept for you until ${day(own.kept_until_us)}.`;
  if (own.state === 'stopped') return `The subscription has ended, so this name no longer works.${kept} Renew the same subscription, and it comes back.`;
  if (own.stops_us === undefined) return null;
  return `The subscription has ended. This name stops working on ${day(own.stops_us)}.${kept} Renew Spywake+ to keep it.`;
}

/** Whether another name can be chosen now, and what to say of when. `time` writes a time of day with its date. */
export function ownNameTurn(own: OwnName, nowUs: number, day: (us: number) => string, time: (us: number) => string): { readonly now: boolean; readonly help: string } {
  const { change_from_us: from, correct_until_us: until } = own;
  if (from === undefined || from <= nowUs) return { now: true, help: 'You can change it once in 30 days.' };
  if (until !== undefined && until > nowUs) {
    return { now: true, help: `For a typing mistake, you can still change it until ${time(until)}. After that, from ${day(from)}.` };
  }
  return { now: false, help: `You can change it again from ${day(from)}.` };
}

/** Until when a former name is kept, on its own row. */
export const keptText = (until: string): string => `You had this name before. It no longer works, and is kept for you until ${until}.`;

// --- Choosing ---------------------------------------------------------------------------------------------------------

/** Before the choice. */
export const PUBLIC_TEXT = 'The name is public: every certificate is listed in open logs. Anybody can find a surname or a street in it.';
export const RULES_TEXT = '3 to 30 letters a to z, digits and hyphens, beginning with a letter.';
/** Shorter isn't worth a question. */
export const SHORTEST = 3;
/** Between the last key and the question. */
export const PAUSE_MS = 500;

const REASONS: Record<OwnNameReason, string> = {
  too_short: 'A name needs at least 3 characters.',
  too_long: 'A name can have 30 characters at most.',
  characters: 'Only letters a to z, digits and hyphens.',
  start: 'A name begins with a letter.',
  end: 'A name can’t end with a hyphen.',
  hyphens: 'Only one hyphen at a time.',
  automatic: 'With exactly ten characters it looks like one of the automatic names. Make it longer or shorter, or add a hyphen.',
  ours: 'We need this name ourselves.',
  brand: 'This is the name of a company.',
  offensive: 'This name isn’t allowed.',
  other: 'This name isn’t allowed.',
};

/** What the field says about a name, and whether it can be taken. */
export function checkText({ name, result, reason }: OwnNameCheck): { readonly line: RowLine; readonly can: boolean } {
  switch (result) {
    case 'free': return { line: { tone: 'info', text: `${full(name)} is free.` }, can: true };
    case 'kept': return { line: { tone: 'info', text: `You had ${full(name)} before. You can take it back.` }, can: true };
    case 'yours': return { line: { tone: 'info', text: 'This is your name already.' }, can: false };
    case 'taken': return { line: { tone: 'bad', text: 'Somebody else has this name.' }, can: false };
    default: return { line: { tone: 'bad', text: REASONS[reason ?? 'other'] ?? REASONS.other }, can: false };
  }
}

/** What a change does to the name there is. */
export function changeText(own: OwnName): string | null {
  return own.name === undefined ? null
    : `${full(own.name)} stops working at once. ${KEPT_90} You can take it back in that time, which counts as a change too.`;
}

/** After choosing, how long it is until the next time. */
export const nextText = 'You can correct a typing mistake on the first day. After that, you can change the name once in 30 days.';

export const giveUpText = (own: OwnName, day: (us: number) => string): string => (own.state === 'stopped' && own.kept_until_us !== undefined
  ? `It stays kept for you until ${day(own.kept_until_us)}. After that, anybody can have it.`
  : `The name stops working at once. ${KEPT_90} The automatic address keeps working.`);

/** Whether this page was opened at the chosen name, which it loses with it. */
export const isOwnHost = (own: OwnName | null, host: string): boolean => own?.name !== undefined && host.toLowerCase() === full(own.name);
/** Where a page that is open at the chosen name goes once another key, or none, is in this server: the name goes with the old one. */
export const afterKey = (own: OwnName | null, host: string, automatic: string | null, held: string | undefined, now: string | undefined): string | null =>
  (automatic !== null && held !== now && isOwnHost(own, host) ? `${automatic}settings/plus` : null);
export const LEAVES_TEXT = 'This page is open at the name that stops. It moves to the automatic address, where you sign in once more.';

/** What happens to the name when the key comes to this server, and when it goes from it. */
export const comesText = 'A name of your own comes along with the key. It works here while the spywake.me name is on, in Settings → Server.';
export const goesText = (own: OwnName | null): string | null => (own?.name === undefined || own.state === 'stopped' ? null
  : `${full(own.name)} stops working until the key is in a server again. The name stays with your subscription.`);
