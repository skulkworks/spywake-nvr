import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  formatCams,
  formatClasses,
  formatDays,
  formatEventId,
  formatPanel,
  formatRoute,
  formatTimeUs,
  isValidSegment,
  lastRouteChange,
  lastRouteWasArrival,
  navigate,
  parseCams,
  parseClasses,
  parseDays,
  parseEventId,
  parsePanel,
  parseRoute,
  parseTimeUs,
  replace,
  rewriteLegacyAddress,
  shouldInterceptClick,
  subscribeRoute,
  type Route,
} from '../src/ui/router';

describe('segment validation', () => {
  const max = 'a'.repeat(64);
  const tooLong = 'a'.repeat(65);

  it.each<[string, boolean]>([
    ['a', true],
    ['A', true],
    ['0', true],
    ['-', true],
    ['Cam-09', true],
    ['01234567-89ab-cdef-0123-456789abcdef', true],
    [max, true],
    ['', false],
    [tooLong, false],
    ['a.b', false],
    ['a_b', false],
    ['a/b', false],
    ['a b', false],
    ['a%20b', false],
    ['a%2fb', false],
    ['..', false],
    ['café', false],
  ])('isValidSegment(%j) === %s', (value, expected) => {
    expect(isValidSegment(value)).toBe(expected);
  });
});

describe('query parsers and formatters', () => {
  it('parses and formats picture time t (microseconds and ISO-8601)', () => {
    expect(parseTimeUs('0')).toBe(0);
    expect(parseTimeUs('1765626195000000')).toBe(1765626195000000);
    expect(formatTimeUs(1765626195000000)).toBe('1765626195000000');

    // ISO-8601 UTC, sub-second microseconds, and timezone offsets
    const utcUs = Date.UTC(2026, 11, 13, 11, 43, 15) * 1000;
    expect(parseTimeUs('2026-12-13T11:43:15Z')).toBe(utcUs);
    expect(parseTimeUs('2026-12-13T11:43:15.123456Z')).toBe(utcUs + 123456);
    expect(parseTimeUs('2026-12-13T04:43:15-07:00')).toBe(utcUs);
    expect(parseTimeUs('2026-12-13T13:43:15+02:00')).toBe(utcUs);

    // Invalid values drop cleanly
    for (const bad of [
      '',
      '-1',
      '12.5',
      'abc',
      '99999999999999999999',
      '2026-02-30T00:00:00Z',
      '2026-13-01T00:00:00Z',
      '2026-12-13T25:00:00Z',
      '2026-12-13T11:43:15',
      '2026-12-13T11:43:15+24:00',
    ]) {
      expect(parseTimeUs(bad)).toBeUndefined();
    }
    expect(formatTimeUs(-1)).toBeUndefined();
    expect(formatTimeUs(1.5)).toBeUndefined();
    expect(formatTimeUs(undefined)).toBeUndefined();
  });

  it('parses and formats ev, panel, days, classes and cams', () => {
    expect(parseEventId('ev-123')).toBe('ev-123');
    expect(parseEventId('bad/id')).toBeUndefined();
    expect(formatEventId('ev-123')).toBe('ev-123');
    expect(formatEventId('')).toBeUndefined();

    expect(parsePanel('1')).toBe(true);
    expect(parsePanel('0')).toBeUndefined();
    expect(parsePanel('true')).toBeUndefined();
    expect(formatPanel(true)).toBe('1');
    expect(formatPanel(false)).toBeUndefined();
    expect(formatPanel(undefined)).toBeUndefined();

    expect(parseDays('all')).toBe('all');
    expect(formatDays('all')).toBe('all');
    expect(parseDays('2026-12-13,2026-12-11,2026-12-13')).toEqual(['2026-12-11', '2026-12-13']);
    expect(parseDays('2026-02-30,bad')).toBeUndefined();
    expect(parseDays('2026-12-13,2026-02-30')).toEqual(['2026-12-13']);
    expect(formatDays(['2026-12-13', '2026-12-11'])).toBe('2026-12-11,2026-12-13');
    expect(formatDays([])).toBeUndefined();

    expect(parseClasses('vehicle,person,person')).toEqual(['person', 'vehicle']);
    expect(parseClasses('animal,BAD,person!')).toEqual(['animal']);
    expect(parseClasses('BAD')).toBeUndefined();
    expect(formatClasses(['vehicle', 'person'])).toBe('person,vehicle');

    expect(parseCams('cam-2,cam-1,cam-2')).toEqual(['cam-1', 'cam-2']);
    expect(parseCams('cam-1,bad.id')).toEqual(['cam-1']);
    expect(parseCams('bad.id')).toBeUndefined();
    expect(formatCams(['cam-2', 'cam-1'])).toBe('cam-1,cam-2');
  });
});

describe('route table and canonical round trips', () => {
  const maxSeg = 'a'.repeat(64);

  const validCases: { input: string; expected: Route; canonical: string }[] = [
    { input: '/', expected: { screen: 'grid', query: {} }, canonical: '/' },
    {
      input: '/?foo=bar',
      expected: { screen: 'grid', query: {}, extra: [['foo', 'bar']] },
      canonical: '/?foo=bar',
    },
    // The all-cameras timeline open: `ov=1`, first in the address whatever came before it.
    { input: '/?ov=1', expected: { screen: 'grid', query: { ov: true } }, canonical: '/?ov=1' },
    {
      input: '/?foo=bar&ov=1',
      expected: { screen: 'grid', query: { ov: true }, extra: [['foo', 'bar']] },
      canonical: '/?ov=1&foo=bar',
    },
    // Any other value is off, and is dropped rather than kept as an unknown key.
    { input: '/?ov=0', expected: { screen: 'grid', query: {} }, canonical: '/' },
    { input: '/?ov=true&x=1', expected: { screen: 'grid', query: {}, extra: [['x', '1']] }, canonical: '/?x=1' },
    { input: '/sign-in', expected: { screen: 'sign-in' }, canonical: '/sign-in' },
    {
      input: '/sign-in?next=%2Fevents',
      expected: { screen: 'sign-in', extra: [['next', '/events']] },
      canonical: '/sign-in?next=%2Fevents',
    },
    {
      input: '/camera/cam-1',
      expected: { screen: 'camera', id: 'cam-1', query: {} },
      canonical: '/camera/cam-1',
    },
    {
      input: `/camera/${maxSeg}`,
      expected: { screen: 'camera', id: maxSeg, query: {} },
      canonical: `/camera/${maxSeg}`,
    },
    {
      input: '/camera/01234567-89ab-cdef-0123-456789abcdef?t=1765626195000000&ev=inc-1&panel=1',
      expected: {
        screen: 'camera',
        id: '01234567-89ab-cdef-0123-456789abcdef',
        query: { t: 1765626195000000, ev: 'inc-1', panel: true },
      },
      canonical: '/camera/01234567-89ab-cdef-0123-456789abcdef?t=1765626195000000&ev=inc-1&panel=1',
    },
    {
      // The camera's events on their own, without the timeline.
      input: '/camera/cam-1?events=1&panel=0',
      expected: { screen: 'camera', id: 'cam-1', query: { events: true } },
      canonical: '/camera/cam-1?events=1',
    },
    {
      // An event opened from a row: `pick=row`, so Save event saves the row; any other pick is not read.
      input: '/camera/cam-1?ev=inc-1&pick=row&panel=1',
      expected: { screen: 'camera', id: 'cam-1', query: { ev: 'inc-1', pick: 'row', panel: true } },
      canonical: '/camera/cam-1?ev=inc-1&pick=row&panel=1',
    },
    {
      input: '/camera/cam-1?pick=clip&ev=inc-1',
      expected: { screen: 'camera', id: 'cam-1', query: { ev: 'inc-1' } },
      canonical: '/camera/cam-1?ev=inc-1',
    },
    {
      input: '/camera/cam-1?panel=1&t=2026-12-13T11:43:15Z&keep=yes',
      expected: {
        screen: 'camera',
        id: 'cam-1',
        query: { t: Date.UTC(2026, 11, 13, 11, 43, 15) * 1000, panel: true },
        extra: [['keep', 'yes']],
      },
      canonical: `/camera/cam-1?t=${Date.UTC(2026, 11, 13, 11, 43, 15) * 1000}&panel=1&keep=yes`,
    },
    {
      input: '/camera/cam-1?t=nope&ev=bad.id&panel=0&other=1',
      expected: {
        screen: 'camera',
        id: 'cam-1',
        query: {},
        extra: [['other', '1']],
      },
      canonical: '/camera/cam-1?other=1',
    },
    {
      input: '/events',
      expected: { screen: 'events', query: {} },
      canonical: '/events',
    },
    {
      input: '/events?days=2026-12-13,2026-12-12&classes=vehicle,person&cams=cam-2,cam-1&ev=ev-9&x=1',
      expected: {
        screen: 'events',
        query: {
          days: ['2026-12-12', '2026-12-13'],
          classes: ['person', 'vehicle'],
          cams: ['cam-1', 'cam-2'],
          ev: 'ev-9',
        },
        extra: [['x', '1']],
      },
      canonical: '/events?days=2026-12-12,2026-12-13&classes=person,vehicle&cams=cam-1,cam-2&ev=ev-9&x=1',
    },
    {
      input: '/events?days=all&ev=ev-1',
      expected: { screen: 'events', query: { days: 'all', ev: 'ev-1' } },
      canonical: '/events?days=all&ev=ev-1',
    },
    {
      input: '/events?days=bad&classes=NOPE&cams=a.b&ev=a/b&stay=ok',
      expected: { screen: 'events', query: {}, extra: [['stay', 'ok']] },
      canonical: '/events?stay=ok',
    },
    {
      input: '/settings',
      expected: { screen: 'settings', segments: [] },
      canonical: '/settings',
    },
    {
      input: '/settings/cameras',
      expected: { screen: 'settings', segments: ['cameras'] },
      canonical: '/settings/cameras',
    },
    {
      input: '/settings/devices/this?tab=1',
      expected: { screen: 'settings', segments: ['devices', 'this'], extra: [['tab', '1']] },
      canonical: '/settings/devices/this?tab=1',
    },
    {
      input: `/settings/A-z-0-9/${maxSeg}`,
      expected: { screen: 'settings', segments: ['A-z-0-9', maxSeg] },
      canonical: `/settings/A-z-0-9/${maxSeg}`,
    },
  ];

  it.each(validCases)('parses and round-trips $input', ({ input, expected, canonical }) => {
    const parsed = parseRoute(input);
    expect(parsed).toEqual(expected);
    const formatted = formatRoute(parsed);
    expect(formatted).toBe(canonical);
    // Canonical form is a fixed point
    expect(parseRoute(formatted)).toEqual(parsed);
    expect(formatRoute(parseRoute(formatted))).toBe(canonical);
  });

  const tooLong = 'a'.repeat(65);
  const notFoundPaths = [
    '/camera',
    '/camera/',
    '/camera/a/b',
    '/camera/a/',
    '/camera//a',
    '/camera/a.b',
    '/camera/..',
    '/camera/a%20b',
    '/camera/a%2fb',
    '/camera/a_b',
    `/camera/${tooLong}`,
    '/camera/café',
    '/settings/',
    '/settings/cameras/',
    '/settings/devices/this/',
    '/settings//cameras',
    '/settings/a//b',
    '/settings/a.b',
    '/settings/..',
    '/settings/cameras/a.b',
    '/settings/a%20b',
    '/settings/a%2fb',
    '/settings/a_b',
    `/settings/${tooLong}`,
    `/settings/ok/${tooLong}`,
    '/sign-in/',
    '/sign-inx',
    '/sign-in/1',
    '/sign%2din',
    '//sign-in',
    '/events/',
    '/eventsx',
    '/events/1',
    '//events',
    '/settingsx',
    '//settings',
    '/camerax',
    '/SIGN-IN',
    '/Events',
    '/Settings',
    '/Camera/a',
    '/index.html',
    '//',
    '/unknown',
  ];

  it.each(notFoundPaths)('routes %s to not-found and preserves round trip', (pathname) => {
    const parsed = parseRoute(pathname);
    expect(parsed).toEqual({ screen: 'not-found', pathname });
    expect(formatRoute(parsed)).toBe(pathname);
    expect(parseRoute(formatRoute(parsed))).toEqual(parsed);
  });

  it('preserves duplicate unknown query keys in order', () => {
    const addr = '/settings?tag=a&tag=b&space=hello+world';
    const parsed = parseRoute(addr);
    expect(parsed).toEqual({
      screen: 'settings',
      segments: [],
      extra: [['tag', 'a'], ['tag', 'b'], ['space', 'hello world']],
    });
    expect(formatRoute(parsed)).toBe(addr);
  });

  it('throws in formatRoute when camera id or settings segment fails the segment rule', () => {
    for (const bad of ['', 'a?t=1', 'a/b', 'a.b', 'a'.repeat(65)]) {
      expect(() => formatRoute({ screen: 'camera', id: bad, query: {} })).toThrow();
      expect(() => formatRoute({ screen: 'settings', segments: ['cameras', bad] })).toThrow();
    }
  });

  it('uses the first value of repeated known keys and keeps valid items in comma lists', () => {
    expect(parseRoute('/camera/cam-1?t=nope&t=5')).toEqual({ screen: 'camera', id: 'cam-1', query: {} });
    expect(formatRoute(parseRoute('/camera/cam-1?t=nope&t=5'))).toBe('/camera/cam-1');

    expect(parseRoute('/camera/cam-1?t=5&t=6')).toEqual({ screen: 'camera', id: 'cam-1', query: { t: 5 } });
    expect(formatRoute(parseRoute('/camera/cam-1?t=5&t=6'))).toBe('/camera/cam-1?t=5');

    expect(parseRoute('/events?days=2026-12-13,2026-02-30')).toEqual({
      screen: 'events',
      query: { days: ['2026-12-13'] },
    });
    expect(formatRoute(parseRoute('/events?days=2026-12-13,2026-02-30'))).toBe('/events?days=2026-12-13');
  });
});

describe('link click interception', () => {
  const origin = 'https://127.0.0.1:8443';
  const plainClick = {
    defaultPrevented: false,
    button: 0,
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
  };
  const plainAnchor = {
    href: `${origin}/settings/cameras?x=1`,
    rawHref: '/settings/cameras?x=1',
    target: '',
    hasDownload: false,
  };

  it('intercepts plain same-origin navigation clicks', () => {
    expect(shouldInterceptClick(plainClick, plainAnchor, origin)).toBe('/settings/cameras?x=1');
  });

  it('leaves modified clicks, other buttons, targets, downloads, hashes and other origins to the browser', () => {
    expect(shouldInterceptClick({ ...plainClick, defaultPrevented: true }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick({ ...plainClick, button: 1 }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick({ ...plainClick, metaKey: true }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick({ ...plainClick, ctrlKey: true }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick({ ...plainClick, shiftKey: true }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick({ ...plainClick, altKey: true }, plainAnchor, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, target: '_blank' }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, hasDownload: true }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, rawHref: '#diagnostics', href: `${origin}/#diagnostics` }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, rawHref: '/#diagnostics', href: `${origin}/#diagnostics` }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, href: 'https://example.invalid/settings' }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, rawHref: '/v0/info', href: `${origin}/v0/info` }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, rawHref: '/assets/x.js', href: `${origin}/assets/x.js` }, origin)).toBeNull();
    expect(shouldInterceptClick(plainClick, { ...plainAnchor, rawHref: '/nope', href: `${origin}/nope` }, origin)).toBeNull();
  });
});

describe('history canonicalization', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('writes canonical addresses in navigate and replace', () => {
    const loc = { pathname: '/', search: '' };
    const pushed: string[] = [];
    const replaced: string[] = [];
    const apply = (url: string) => {
      const q = url.indexOf('?');
      loc.pathname = q === -1 ? url : url.slice(0, q);
      loc.search = q === -1 ? '' : url.slice(q);
    };
    vi.stubGlobal('location', loc);
    vi.stubGlobal('history', {
      pushState: (_state: unknown, _title: string, url: string) => {
        pushed.push(url);
        apply(url);
      },
      replaceState: (_state: unknown, _title: string, url: string) => {
        replaced.push(url);
        apply(url);
      },
    });

    navigate('/camera/x?foo=1&t=5');
    expect(pushed).toEqual(['/camera/x?t=5&foo=1']);
    expect(loc).toEqual({ pathname: '/camera/x', search: '?t=5&foo=1' });

    replace('/camera/x?foo=2&panel=1&t=9');
    expect(replaced).toEqual(['/camera/x?t=9&panel=1&foo=2']);
    expect(loc).toEqual({ pathname: '/camera/x', search: '?t=9&panel=1&foo=2' });
  });
});

describe('how the current entry was reached, and the state a replace keeps', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('knows a push, a replace and a pop (Back or Forward), until the next change', () => {
    const loc = { pathname: '/', search: '' };
    const apply = (url: string) => {
      const q = url.indexOf('?');
      loc.pathname = q === -1 ? url : url.slice(0, q);
      loc.search = q === -1 ? '' : url.slice(q);
    };
    let popstate: (() => void) | undefined;
    vi.stubGlobal('location', loc);
    vi.stubGlobal('window', { addEventListener: (_type: string, listener: () => void) => { popstate = listener; } });
    vi.stubGlobal('history', { pushState: (_s: unknown, _t: string, url: string) => apply(url), replaceState: (_s: unknown, _t: string, url: string) => apply(url) });
    subscribeRoute(() => {});
    navigate('/events?days=all');
    expect(lastRouteChange()).toBe('push');
    replace('/events');
    expect(lastRouteChange()).toBe('replace');
    expect(lastRouteWasArrival()).toBe(false);
    replace('/events?days=all', { arrival: true });
    expect(lastRouteChange()).toBe('replace');
    expect(lastRouteWasArrival()).toBe(true);
    navigate('/events');
    expect(lastRouteWasArrival()).toBe(false);
    popstate?.();
    expect(lastRouteChange()).toBe('pop');
    navigate('/settings');
    expect(lastRouteChange()).toBe('push');
  });

  it('keeps the entry’s own state when asked, and clears it otherwise', () => {
    const loc = { pathname: '/events', search: '' };
    const states: unknown[] = [];
    vi.stubGlobal('location', loc);
    vi.stubGlobal('history', {
      state: { swEventsPlace: { pages: 3 } },
      pushState: () => { throw new Error('no new entry'); },
      replaceState: (state: unknown, _title: string, url: string) => {
        states.push(state);
        loc.search = url.slice(url.indexOf('?'));
      },
    });
    replace('/events?classes=person', { keepState: true });
    replace('/events?classes=animal');
    expect(states).toEqual([{ swEventsPlace: { pages: 3 } }, null]);
  });
});

describe('notification links (incident=)', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('reads incident= as ev on the Events and camera routes, and formats it as ev', () => {
    const events = parseRoute('/events?incident=abc-1');
    expect(events).toEqual({ screen: 'events', query: { ev: 'abc-1' }, extra: undefined });
    expect(formatRoute(events)).toBe('/events?ev=abc-1');
    const camera = parseRoute('/camera/front?incident=abc-1&t=5');
    expect(camera).toEqual({ screen: 'camera', id: 'front', query: { t: 5, ev: 'abc-1' }, extra: undefined });
    expect(formatRoute(camera)).toBe('/camera/front?t=5&ev=abc-1');
  });

  it('lets ev win when both are given, and drops an invalid incident', () => {
    expect(parseRoute('/events?incident=old&ev=new')).toEqual({ screen: 'events', query: { ev: 'new' }, extra: undefined });
    expect(parseRoute('/events?incident=no%20way')).toEqual({ screen: 'events', query: {}, extra: undefined });
  });

  it('leaves incident= alone on routes that take no event', () => {
    expect(parseRoute('/?incident=abc')).toEqual({ screen: 'grid', query: {}, extra: [['incident', 'abc']] });
  });

  it('rewrites the address to the ev form in place, once', () => {
    const loc = { pathname: '/events', search: '?incident=abc-1&days=2026-12-01' };
    const replaced: string[] = [];
    vi.stubGlobal('location', loc);
    vi.stubGlobal('history', {
      pushState: () => { throw new Error('no new entry'); },
      replaceState: (_state: unknown, _title: string, url: string) => {
        replaced.push(url);
        const q = url.indexOf('?');
        loc.pathname = q === -1 ? url : url.slice(0, q);
        loc.search = q === -1 ? '' : url.slice(q);
      },
    });
    rewriteLegacyAddress();
    expect(replaced).toEqual(['/events?days=2026-12-01&ev=abc-1']);
    rewriteLegacyAddress();
    expect(replaced).toHaveLength(1);
  });
});
