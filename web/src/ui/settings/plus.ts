// Spywake+ in words: how the key stands, what else needs it, and the dot
// in the sidebar. Plain TypeScript, tested without a browser. The server says whether there is anything to show
// (`offered`), and never gives more of the key than its last four characters.
import { writable } from 'svelte/store';
import type { PlusAccess } from '../../lib/sw/api';
import type { RowLine } from './lines';
import type { Attention } from './sections';

export const PLUS_CAPABILITY = 'server.plus.v1';
/** What the section and search need beside the server's own capabilities: a server whose service takes keys. */
export const PLUS_OFFERED = 'plus.offered';
/** What the server last said, while an administrator has Settings open. */
export const plusAccess = writable<PlusAccess | null>(null);

/** In place of the help of whatever needs it, here and nowhere else in other words. */
export const NEEDS_PLUS = 'Needs Spywake+ on this server.';
export const needsPlus = (plus: PlusAccess | null): boolean => plus !== null && plus.offered && plus.required && !plus.active;

/** Whether the section's own address shows it: also while the first answer, `null` until then, is on its way. */
export const plusAddressed = (plus: PlusAccess | null, asks: boolean): boolean => (plus ? plus.offered : asks);

/** The last four letters and digits of a key somebody typed, as the server gives them of its own. */
export const keyEnding = (key: string): string => key.replace(/[^A-Za-z0-9]/g, '').slice(-4).toUpperCase();

export const PLUS_SITE = 'https://spywake.com/plus';
const GOES_ON = 'Recording goes on as before.';
const UNCHECKED = 'Couldn’t check the key just now. Nothing changes, and it is tried again by itself.';
const WHAT = 'Alerts in the apps and watching from away';

export type PlusStanding = {
  readonly tone: 'good' | 'slow' | 'bad';
  readonly label: string;
  readonly help: string | null;
  /** What came of the last check, when that is worth a line. */
  readonly line: RowLine | null;
  /** The key can be taken back from the server that has it. */
  readonly canMove: boolean;
  /** The key no longer does, or won't for long: another one can be entered. */
  readonly wantsKey: boolean;
};

/** How the key stands, or null without one. `day` writes a date as the page does. */
export function plusStanding(plus: PlusAccess, day: (us: number) => string): PlusStanding | null {
  if (plus.key_ending === undefined) return null;
  const line: RowLine | null = plus.problem === 'unreachable' ? { tone: 'slow', text: UNCHECKED } : null;
  const usual = { line, canMove: false, wantsKey: true };
  const works = plus.active && plus.works_until_us !== undefined
    ? `${WHAT} work until ${day(plus.works_until_us)}. ${GOES_ON}`
    : `${WHAT} no longer work. ${GOES_ON}`;
  if (plus.problem === 'another_server') {
    return {
      ...usual, tone: 'bad', label: 'In use elsewhere', canMove: true,
      help: `This key is in use on another server${plus.server ? `, ${plus.server}` : ''}.`,
    };
  }
  if (plus.problem === 'unknown_key') return { ...usual, tone: plus.active ? 'slow' : 'bad', label: 'No longer known', help: `The shop doesn’t know this key any more. ${works}` };
  switch (plus.status) {
    case 'active':
      // Not checked for a month, although the year isn't over.
      if (!plus.active) return { ...usual, tone: 'bad', label: 'Not checked for a while', help: works };
      return { ...usual, tone: 'good', label: plus.until_us === undefined ? 'Active' : `Active until ${day(plus.until_us)}`, help: null, wantsKey: false };
    case 'expired':
      return { ...usual, tone: plus.active ? 'slow' : 'bad', label: plus.until_us === undefined ? 'Ended' : `Ended on ${day(plus.until_us)}`, help: works };
    case 'suspended':
      return { ...usual, tone: 'bad', label: 'On hold', help: `The shop has put this key on hold. ${works}` };
    case 'revoked':
      return { ...usual, tone: 'bad', label: 'Taken back', help: `The shop has taken this key back, as after a refund. ${works}` };
    default:
      // Nothing is known yet, or something this page doesn't know.
      return { ...usual, tone: plus.active ? 'good' : 'slow', label: plus.active ? 'Active' : 'Not active', help: null };
  }
}

/** An amber dot once the key has ended or is used elsewhere. Without a key, or with the shop away, there is nothing to do. */
export function plusAttention(plus: PlusAccess | null): Attention {
  const wantsKey = plus?.offered && plusStanding(plus, String)?.wantsKey;
  return { count: null, level: wantsKey ? 'amber' : 'none' };
}

/** What a sheet says before the key goes, or comes from another server. */
export const REMOVE_TEXT = `The key can then be used on another server. ${WHAT} stop here. ${GOES_ON}`;
export const MOVE_TEXT = `The other server loses Spywake+. ${WHAT} stop there, and it goes on recording.`;
