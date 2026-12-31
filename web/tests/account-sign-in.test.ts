import { expect, it, vi } from 'vitest';
import { accountFailure, failureField, takeLocalTicket, takePasswordLink, TICKET_TEXT, ticketProblem } from '../src/ui/account-sign-in';
import { formatRoute, parseRoute } from '../src/ui/router';

it('keeps a setup or reset token in memory and immediately replaces the history entry', () => {
  const replace = vi.fn();
  const token = 'A'.repeat(43);
  for (const pathname of ['/password/setup', '/password/reset']) {
    expect(takePasswordLink({ pathname, hash: '#' + token }, replace)).toBe(token);
    expect(replace).toHaveBeenLastCalledWith(pathname);
    expect(formatRoute(parseRoute(pathname + '#' + token))).toBe(pathname);
  }
  expect(takePasswordLink({ pathname: '/password/reset', hash: '#invalid' }, replace)).toBeNull();
  expect(replace).toHaveBeenCalledTimes(3);
  expect(takePasswordLink({ pathname: '/sign-in', hash: '#' + token }, replace)).toBeNull();
});

it('takes an app’s ticket out of the address and keeps the page it leads to', () => {
  const replace = vi.fn();
  const at = { pathname: '/sign-in', search: '?next=%2Fsettings%2Fserver', hash: '#ticket=app.' + 'A'.repeat(43) };
  expect(takeLocalTicket(at, replace)).toBe('app.' + 'A'.repeat(43));
  expect(replace).toHaveBeenCalledWith('/sign-in?next=%2Fsettings%2Fserver');
});

it('says why a sign-in link did not work', () => {
  const refused = (status: number, code: 'unauthenticated' | 'conflict', reason?: string) =>
    ticketProblem({ ok: false, kind: 'api', code, status, error: { code, message: '', reason } });
  expect(refused(401, 'unauthenticated')).toBe('expired');
  expect(refused(409, 'conflict')).toBe('expired');
  expect(refused(409, 'conflict', 'signed_in_as_another')).toBe('other');
  expect(ticketProblem({ ok: false, kind: 'network', message: '' })).toBe('expired');
  expect(ticketProblem({ ok: true, value: undefined, headers: new Headers(), status: 204 })).toBeNull();
  expect(TICKET_TEXT.expired).toBe('This sign-in link has expired. Open it again from where you started.');
  expect(TICKET_TEXT.other).toBe('This browser is signed in as someone else. Sign out first, then open the link again.');
});

it('uses the retry duration and gives the same message for a refused email or password', () => {
  expect(accountFailure({ ok: false, kind: 'api', code: 'rate_limited', error: { code: 'rate_limited', message: '' }, status: 429, retryAfter: 900 }, 'password')).toContain('900 seconds');
  expect(accountFailure({ ok: false, kind: 'api', code: 'unauthenticated', error: { code: 'unauthenticated', message: '' }, status: 401 }, 'password')).toBe('The email address or password didn’t work.');
});

it('explains how to sign in when the server cannot send codes', () => {
  expect(accountFailure({
    ok: false, kind: 'api', code: 'account_email_unavailable', status: 409,
    error: { code: 'account_email_unavailable', message: '', reason: 'sign_in_email_not_configured' },
  }, 'password')).toBe('This server can’t send sign-in codes because email isn’t set up. On the server’s computer, run “spywake sign-in-link” in a terminal or, if it’s a Mac, choose Open Web UI in the Spywake Server menu.');
});

it('puts a failure with the field it is about, and nowhere when it is about neither', () => {
  const refused = (status: number, reason?: string) =>
    ({ ok: false, kind: 'api', code: 'unauthenticated', status, error: { code: 'unauthenticated', message: '', reason } }) as const;
  expect(failureField(refused(401), 'code')).toBe('code');
  expect(failureField(refused(400, 'short_password'), 'link')).toBe('password');
  // Which of the two was wrong is never said, and a used link has no field.
  expect(failureField(refused(401), 'password')).toBeNull();
  expect(failureField(refused(401), 'link')).toBeNull();
  expect(failureField({ ok: false, kind: 'network', message: '' }, 'code')).toBeNull();
});
