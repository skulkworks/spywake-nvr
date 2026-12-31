import { describe, expect, it } from 'vitest';
import { parseRoute } from '../src/ui/router';
import {
  announcement, normalizeCode, PROBLEM_TEXT, RATE_LIMIT_TEXT, signInAddress, WAIT_OVER_TEXT, waitText, WANTED_MAX_LENGTH, wantedAddress,
} from '../src/ui/sign-in';

it('drops spaces and line breaks around and inside a pasted code', () => {
  expect(normalizeCode('  abc-DEF_123\n')).toBe('abc-DEF_123');
  expect(normalizeCode('\r\n\tabc\r\n')).toBe('abc');
  expect(normalizeCode('abc-\nDEF')).toBe('abc-DEF');
  expect(normalizeCode(' \n ')).toBe('');
});

it.each([
  ['/camera/abc?t=5', '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5'],
  ['/camera/abc?panel=1', '/sign-in?next=%2Fcamera%2Fabc%3Fpanel%3D1'],
  ['/settings/devices', '/sign-in?next=%2Fsettings%2Fdevices'],
  ['/events?days=all', '/sign-in?next=%2Fevents%3Fdays%3Dall'],
  ['/', '/sign-in'],
  ['/?', '/sign-in'],
  ['/sign-in', '/sign-in'],
  ['/sign-in?next=%2Fcamera%2Fabc', '/sign-in'],
  ['https://example.com/camera/abc', '/sign-in'],
  ['//example.com/camera/abc', '/sign-in'],
  ['/\\example.com', '/sign-in'],
])('carries %s through sign-in as %s', (wanted, address) => {
  expect(signInAddress(wanted)).toBe(address);
});

it.each([
  ['/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5', '/camera/abc?t=5'],
  ['/sign-in?next=%2Fcamera%2Fabc%3Fpanel%3D1%26x%3Dy', '/camera/abc?panel=1&x=y'],
  ['/sign-in', '/'],
  ['/sign-in?other=1', '/'],
  ['/sign-in?next=', '/'],
  ['/sign-in?next=https%3A%2F%2Fexample.com%2F', '/'],
  ['/sign-in?next=%2F%2Fexample.com%2F', '/'],
  ['/sign-in?next=%2Fsign-in%3Fnext%3D%252Fcamera%252Fabc', '/'],
  ['/camera/abc?next=%2Fsettings', '/'],
  // Browsers drop tabs and line breaks from an address, so each of these would reach another origin.
  ['/sign-in?next=%2F%09%2Fevil.com', '/'],
  ['/sign-in?next=%2F%0A%2Fevil.com', '/'],
  ['/sign-in?next=%2F%0D%2Fevil.com', '/'],
  ['/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5%09', '/'],
  ['/sign-in?next=%2Fcamera%2Fabc%00', '/'],
  // Addresses the application does not draw.
  ['/sign-in?next=%2Fv0%2Flogout', '/'],
  ['/sign-in?next=%2Fassets%2Fapp.js', '/'],
  ['/sign-in?next=%2Fnope', '/'],
  ['/sign-in?next=%2Fsettings%2F', '/'],
])('after signing in on %s goes to %s', (address, expected) => {
  expect(wantedAddress(parseRoute(address))).toBe(expected);
});

it('sends an over-long wanted address to the grid, and keeps one at the limit', () => {
  const long = '/camera/abc?x=' + 'a'.repeat(50 * 1024);
  expect(wantedAddress(parseRoute('/sign-in?' + new URLSearchParams([['next', long]])))).toBe('/');
  expect(signInAddress(long)).toBe('/sign-in');
  const atLimit = '/camera/abc?x=' + 'a'.repeat(WANTED_MAX_LENGTH - '/camera/abc?x='.length);
  expect(atLimit.length).toBe(WANTED_MAX_LENGTH);
  expect(wantedAddress(parseRoute('/sign-in?' + new URLSearchParams([['next', atLimit]])))).toBe(atLimit);
});

it('signed out on an address the application does not draw, remembers nothing', () => {
  for (const address of ['/v0/logout', '/assets/app.js', '/nope', '/\t/evil.com', '/\n/evil.com']) {
    expect(signInAddress(address)).toBe('/sign-in');
  }
});

it('round-trips every wanted address through the sign-in address', () => {
  for (const wanted of ['/camera/abc?t=5', '/camera/abc?t=5&ev=e1&panel=1', '/settings', '/events?days=all&cams=a,b']) {
    expect(wantedAddress(parseRoute(signInAddress(wanted)))).toBe(wanted);
  }
});

it('words every problem plainly, without server codes', () => {
  for (const sentence of [...Object.values(PROBLEM_TEXT), RATE_LIMIT_TEXT]) {
    expect(sentence).not.toMatch(/unauthenticated|already_issued|expired_|rate_limited|HTTP|\b4\d\d\b|\b5\d\d\b/);
    expect(sentence.length).toBeGreaterThan(10);
  }
  expect(new Set(Object.values(PROBLEM_TEXT)).size).toBe(Object.keys(PROBLEM_TEXT).length);
  expect(waitText(42)).toBe('42 s');
  expect(waitText(0.2)).toBe('1 s');
  expect(waitText(-3)).toBe('0 s');
});

describe('what a screen reader hears', () => {
  const none = { problem: null, waitSeconds: 0 } as const;
  const waiting = (waitSeconds: number) => ({ problem: 'rate-limited', waitSeconds }) as const;

  it('reads a wait once when it appears, not on every count, and says when it is over', () => {
    expect(announcement(none, waiting(60))).toBe(`${RATE_LIMIT_TEXT} 60 s.`);
    expect(announcement(waiting(60), waiting(59))).toBeNull();
    expect(announcement(waiting(2), waiting(1))).toBeNull();
    expect(announcement(waiting(1), none)).toBe(WAIT_OVER_TEXT);
    expect(WAIT_OVER_TEXT).not.toBe('');
  });

  it('reads a wait that follows another problem, and the problem that ends a wait', () => {
    expect(announcement({ problem: 'wrong', waitSeconds: 0 }, waiting(5))).toBe(`${RATE_LIMIT_TEXT} 5 s.`);
    expect(announcement(waiting(3), { problem: 'unreachable', waitSeconds: 0 })).toBe(PROBLEM_TEXT.unreachable);
  });

  it('reads each other problem when it appears, clears when it goes, and stays quiet when nothing changes', () => {
    for (const [problem, sentence] of Object.entries(PROBLEM_TEXT) as [keyof typeof PROBLEM_TEXT, string][]) {
      expect(announcement(none, { problem, waitSeconds: 0 })).toBe(sentence);
      expect(announcement({ problem, waitSeconds: 0 }, { problem, waitSeconds: 0 })).toBeNull();
      expect(announcement({ problem, waitSeconds: 0 }, none)).toBe('');
    }
    expect(announcement({ problem: 'wrong', waitSeconds: 0 }, { problem: 'used', waitSeconds: 0 })).toBe(PROBLEM_TEXT.used);
    expect(announcement(none, none)).toBeNull();
  });
});
