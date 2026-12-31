import { describe, expect, it } from 'vitest';
import { addressWithGridTime, addressWithOverview, gridTimeInRoute, overviewInRoute } from '../src/ui/grid-overview';
import { parseRoute } from '../src/ui/router';

describe('the all-cameras timeline in the grid’s address', () => {
  it('is open only on the grid with ov=1', () => {
    expect(overviewInRoute(parseRoute('/?ov=1'))).toBe(true);
    expect(overviewInRoute(parseRoute('/?x=1&ov=1'))).toBe(true);
    expect(overviewInRoute(parseRoute('/'))).toBe(false);
    expect(overviewInRoute(parseRoute('/?ov=0'))).toBe(false);
    expect(overviewInRoute(parseRoute('/?ov='))).toBe(false);
    // Another screen's address never opens it, whatever it carries.
    expect(overviewInRoute(parseRoute('/events?ov=1'))).toBe(false);
    expect(overviewInRoute(parseRoute('/camera/front?ov=1'))).toBe(false);
  });

  it('writes ov=1 to open and takes it out to close, keeping everything else', () => {
    expect(addressWithOverview(parseRoute('/'), true)).toBe('/?ov=1');
    expect(addressWithOverview(parseRoute('/?ov=1'), false)).toBe('/');
    expect(addressWithOverview(parseRoute('/?foo=bar'), true)).toBe('/?ov=1&foo=bar');
    expect(addressWithOverview(parseRoute('/?ov=1&foo=bar'), false)).toBe('/?foo=bar');
    // Already as asked: the same address.
    expect(addressWithOverview(parseRoute('/?ov=1'), true)).toBe('/?ov=1');
    expect(addressWithOverview(parseRoute('/'), false)).toBe('/');
  });

  it('writes nothing for an address that is not the grid’s', () => {
    expect(addressWithOverview(parseRoute('/events'), true)).toBeNull();
    expect(addressWithOverview(parseRoute('/camera/front?t=5'), false)).toBeNull();
    expect(addressWithOverview(parseRoute('/settings'), true)).toBeNull();
  });
});

it('round trips a shared time independently of the timeline toggle', () => {
  const base = parseRoute('/?ov=1&extra=kept');
  const at = addressWithGridTime(base, 1234)!;
  expect(at).toBe('/?ov=1&t=1234&extra=kept');
  expect(gridTimeInRoute(parseRoute(at))).toBe(1234);
  expect(addressWithOverview(parseRoute(at), false)).toBe('/?t=1234&extra=kept');
  expect(addressWithGridTime(parseRoute(at), null)).toBe('/?ov=1&extra=kept');
  expect(gridTimeInRoute(parseRoute('/?t=-1'))).toBeNull();
  expect(addressWithGridTime(parseRoute('/camera/front?t=1234'), null)).toBeNull();
});
