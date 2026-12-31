// The rows of Add Cameras: what each found camera is, in address order, and whether it is a camera already.
import type { AddedCamera, ApiError, Candidate } from './lib/sw/api';

/**
 * What a row offers: the camera it already is, approval of its RTSP port, or Add with the last add's error. An added
 * row's `match` is `key` when the camera is this device for certain, and `address` when only an address matched, so the
 * device may still be another one and can be added anyway.
 */
export type RowState =
  | {
    readonly kind: 'added'; readonly id: string; readonly name: string | null; readonly match: 'key' | 'address';
    /** An add anyway that failed, beside an address match. */
    readonly error: string | null;
    /** An add anyway that needs this RTSP port approved, offered beside the address match. */
    readonly port: number | null;
  }
  /** Approval of an RTSP port; `login` when the add that asked for it carried a login entered on the row. */
  | { readonly kind: 'approve'; readonly port: number; readonly login: boolean }
  /** Add, with the last add's error; `login` when no saved login fit, so the row offers to enter one. */
  | { readonly kind: 'add'; readonly error: string | null; readonly login: boolean };

/** The reasons an add gives when no login was sent or accepted: the row offers to enter one. */
const LOGIN_REASONS = new Set(['no_credential', 'credential_refused']);

const BASIC_ONLY = 'This camera only accepts a password sent in a form anyone on the network can read, so the server didn’t send it.';

/**
 * A refused add in the row's words. `entered` says the add carried a login entered on the row. The server's own
 * sentence is shown as it is; an answer that is only its code (an older server) is put in a sentence.
 */
export function addError(error: ApiError, entered: boolean): string {
  if (error.reason === 'basic_only' || error.message === 'basic_only') return BASIC_ONLY;
  if (error.reason === 'credential_refused' && entered) return 'The camera refused this login. Check the user name and password, then try again.';
  if (error.reason && LOGIN_REASONS.has(error.reason) && !entered) return `${error.message.replace(/\.?$/, '.')} Enter its login to add it.`;
  if (error.message === error.code.replaceAll('_', ' ')) return `The server couldn’t add this camera (${error.message}).`;
  return error.message;
}

/** The device's make and model as it advertised them, without the make twice, or words saying neither was given. */
export function deviceName(candidate: Candidate): string {
  const make = candidate.make?.trim() ?? '';
  const model = candidate.model?.trim() ?? '';
  if (make && model) return model.toLowerCase().startsWith(make.toLowerCase()) ? model : `${make} ${model}`;
  return make || model || 'Make and model not given';
}

export function addedText(name: string | null): string {
  return name ? `Added as ${name}` : 'Added';
}

/** The line over the rows: how many were found, and how many of them are cameras already. */
export function foundSummary(found: number, added: number): string {
  const count = `${found} camera${found === 1 ? '' : 's'} found`;
  if (!added) return count;
  return `${count} · ${added === found ? 'all' : added} added`;
}

/** An address as numbers to compare: IPv4 first (rank 0), then IPv6 (rank 1); a host name is rank 2. */
function numbers(address: string): { rank: number; parts: number[] } {
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(address)) return { rank: 0, parts: address.split('.').map(Number) };
  const bare = address.replace(/^\[|\]$/g, '');
  if (bare.includes(':') && /^[\da-f:.]+$/i.test(bare)) {
    const [head, tail] = bare.split('::');
    // A dotted IPv4 part at the end (IPv4-mapped or -compatible) is its two 16-bit groups.
    const group = (g: string) => {
      if (!g.includes('.')) return [parseInt(g, 16) || 0];
      const [a = 0, b = 0, c = 0, d = 0] = g.split('.').map(Number);
      return [a * 256 + b, c * 256 + d];
    };
    const groups = (part: string | undefined) => (part ? part.split(':').flatMap(group) : []);
    const before = groups(head);
    const after = groups(tail);
    const fill = tail === undefined ? [] : Array(Math.max(0, 8 - before.length - after.length)).fill(0);
    return { rank: 1, parts: [...before, ...fill, ...after] };
  }
  return { rank: 2, parts: [] };
}

/** Addresses in the order a person reads them: IPv4 by number, then IPv6 by number, then host names by name. */
export function compareAddresses(a: string, b: string): number {
  const x = numbers(a);
  const y = numbers(b);
  if (x.rank !== y.rank) return x.rank - y.rank;
  if (x.rank === 2) return a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
  for (let i = 0; i < Math.max(x.parts.length, y.parts.length); i++) {
    const d = (x.parts[i] ?? 0) - (y.parts[i] ?? 0);
    if (d) return d;
  }
  return 0;
}

/** A copy of the candidates in address order, ties by candidate ID. */
export function sortCandidates(candidates: readonly Candidate[]): Candidate[] {
  return candidates.toSorted((a, b) => compareAddresses(a.address, b.address) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

/**
 * A row's state from the job's candidate and this sheet's add of it, if any (`entered`: that add was pinned to a login
 * entered on the row). The add's camera is the row's, the device's own, by the name the add answered,
 * or the job's when an older server gave none.
 */
/**
 * A port the row still has to approve: the port, and whether the add that asked for it carried a login entered on the
 * row. It lasts until an add for the row is answered, so a request that fails keeps it.
 */
export type PendingApproval = { readonly port: number; readonly login: boolean };

/**
 * What a row offers. `entered` says the add answered by `outcome` carried a login entered on the row; `pending` is the
 * row's port still to approve, which stands in for an answer a failed request left the row without.
 */
export function rowState(candidate: Candidate, outcome: AddedCamera | undefined, entered = false, pending?: PendingApproval): RowState {
  if (outcome?.camera_id) {
    const id = outcome.camera_id;
    const name = outcome.camera_name ?? (candidate.camera_id === id ? candidate.camera_name ?? null : null);
    return { kind: 'added', id, name, match: 'key', error: null, port: null };
  }
  const answered = outcome?.error?.code === 'unsupported_feature' && outcome.rtsp_port != null ? outcome.rtsp_port : null;
  const port = outcome ? answered : pending?.port ?? null;
  const needsLogin = outcome ? entered : pending?.login ?? false;
  const error = port === null && outcome?.error ? addError(outcome.error, entered) : null;
  const login = port === null && !!outcome?.error?.reason && LOGIN_REASONS.has(outcome.error.reason);
  if (candidate.camera_id) {
    // Still the camera it matched, and counted, whatever an add anyway answered.
    return { kind: 'added', id: candidate.camera_id, name: candidate.camera_name ?? null, match: candidate.camera_match ?? 'key', error, port };
  }
  if (port !== null) return { kind: 'approve', port, login: needsLogin };
  return { kind: 'add', error, login };
}
