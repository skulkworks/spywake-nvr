import type { Result } from '../lib/sw/control';

/** Read the email-link token into memory and immediately replace the browser history entry. */
export function takePasswordLink(
  { pathname, hash }: Pick<Location, 'pathname' | 'hash'>,
  replace: (path: string) => void,
): string | null {
  if ((pathname !== '/password/setup' && pathname !== '/password/reset') || !hash) return null;
  replace(pathname);
  const token = hash.slice(1);
  return /^[A-Za-z0-9_-]{43}$/.test(token) ? token : null;
}

/** Remove a sign-in ticket, the owner's or an app's, from history before making any request. */
export function takeLocalTicket(
  { pathname, search, hash }: Pick<Location, 'pathname' | 'search' | 'hash'>,
  replace: (path: string) => void,
): string | null {
  const prefix = '#ticket=';
  if (pathname !== '/sign-in' || !hash.startsWith(prefix)) return null;
  replace(pathname + search);
  return hash.slice(prefix.length);
}

/** Why a sign-in link did nothing: it can't be used, or this browser is already signed in to another account. */
export type TicketProblem = 'expired' | 'other';

export const TICKET_TEXT: Readonly<Record<TicketProblem, string>> = {
  expired: 'This sign-in link has expired. Open it again from where you started.',
  other: 'This browser is signed in as someone else. Sign out first, then open the link again.',
};

export function ticketProblem(result: Result<unknown>): TicketProblem | null {
  if (result.ok) return null;
  return result.kind === 'api' && result.error.reason === 'signed_in_as_another' ? 'other' : 'expired';
}

/** What the account form asks for: email and password, the emailed code, a password from a link, or where to send a reset link. */
export type AccountStep = 'password' | 'code' | 'link' | 'forgot';

/** The field a failure is about, to say it there; null when it is about neither or it isn't known which. */
export function failureField(result: Exclude<Result<unknown>, { ok: true }>, step: AccountStep): 'password' | 'code' | null {
  if (result.kind !== 'api') return null;
  if (step === 'code' && result.status === 401) return 'code';
  return result.error.reason === 'short_password' ? 'password' : null;
}

/** How long to wait when the server says there were too many tries; a minute when it doesn't say. */
export const retrySeconds = (asked: number | undefined): number => (asked !== undefined && asked > 0 ? asked : 60);

export const tooManyText = (seconds: number): string => `Too many tries. Try again in ${seconds === 1 ? '1 second' : `${seconds} seconds`}.`;

/** Failure text for each account sign-in step. */
export function accountFailure(result: Exclude<Result<unknown>, { ok: true }>, step: AccountStep): string {
  if (result.kind === 'api') {
    if (result.status === 429) return tooManyText(retrySeconds(result.retryAfter));
    if (result.status === 401) {
      if (step === 'code') return 'That code didn’t work. Check it or start again for a new one.';
      if (step === 'link') return 'This link is no longer valid. Ask the owner for a new setup email or reset your password.';
      return 'The email address or password didn’t work.';
    }
    if (result.error.reason === 'sign_in_email_not_configured') {
      return 'This server can’t send sign-in codes because email isn’t set up. On the server’s computer, run “spywake sign-in-link” in a terminal or, if it’s a Mac, choose Open Web UI in the Spywake Server menu.';
    }
    if (result.error.reason === 'short_password') return 'Use at least 10 characters.';
    if (result.error.code === 'account_email_unavailable') return result.error.message;
  }
  return result.kind === 'network' ? 'Can’t reach the server. Check your connection and try again.' : 'Couldn’t complete the request. Try again.';
}
