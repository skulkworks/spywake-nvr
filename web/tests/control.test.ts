import { expect, it, vi } from 'vitest';
import activityFixture from '../../crates/sw-api/fixtures/activity.json';
import activityDaysFixture from '../../crates/sw-api/fixtures/activity-days.json';
import coverageSummaryFixture from '../../crates/sw-api/fixtures/coverage-summary.json';
import cameraTracksFixture from '../../crates/sw-api/fixtures/camera-tracks.json';
import incidentsPageFixture from '../../crates/sw-api/fixtures/incidents-page.json';
import { allPages, Control, versionTag } from '../src/lib/sw/control';

const origin = 'https://127.0.0.1';

it('uses cookie delivery, a repeatable action key and same-origin HTTPS', async () => {
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json({}, { status: 201 }));
  const client = new Control(origin, send);
  const key = '00000000-0000-4000-8000-000000000001';
  await client.redeem({ code: 'example', name: 'Test' }, key);
  const [url, request] = send.mock.calls[0];
  expect(url).toBe(origin + '/v0/pairings/redeem');
  expect(request).toMatchObject({ method: 'POST', mode: 'same-origin', credentials: 'same-origin', redirect: 'error' });
  expect(new Headers(request?.headers).get('Idempotency-Key')).toBe(key);
  expect(JSON.parse(String(request?.body))).toEqual({ code: 'example', delivery: 'cookie', name: 'Test' });
  expect(() => new Control('http://127.0.0.1', send)).toThrow();
});

it('uses exclusive edit preconditions and leaves logout unkeyed', async () => {
  const body = { name: 'disk', purpose: 'footage', directory: '/recordings', reserve_bytes: 0 } as const;
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ id: 'id', version: 42, value: body }, { status: 201 }))
    .mockResolvedValueOnce(Response.json({ id: 'id', version: 42 }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  const client = new Control(origin, send);
  expect(await client.putStorage('id', body, { create: true }))
    .toMatchObject({ ok: true, status: 201, value: { id: 'id', version: 42, value: body } });
  expect(await client.deleteStorage('id', versionTag(42)))
    .toMatchObject({ ok: true, value: { id: 'id', version: 42 } });
  expect(await client.logout()).toMatchObject({ ok: true });
  expect(new Headers(send.mock.calls[0][1]?.headers).get('If-None-Match')).toBe('*');
  expect(new Headers(send.mock.calls[1][1]?.headers).get('If-Match')).toBe('"42"');
  expect(new Headers(send.mock.calls[2][1]?.headers).has('Idempotency-Key')).toBe(false);
});

it('preserves known and unfamiliar errors with metadata', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ code: 'stale_version', message: 'Stale', current_version: 3 }, { status: 412 }))
    .mockResolvedValueOnce(Response.json({ code: 'future', message: 'Future' }, { status: 429, headers: { 'Retry-After': '3' } }));
  const client = new Control(origin, send);
  expect(await client.info()).toMatchObject({ ok: false, code: 'stale_version', error: { current_version: 3 } });
  expect(await client.info()).toMatchObject({ ok: false, code: 'unknown', retryAfter: 3, error: { code: 'future' } });
});

it('keeps page size stable and walks opaque cursors', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ items: [1], next_cursor: 'a+b' }))
    .mockResolvedValueOnce(Response.json({ items: [2], next_cursor: null }));
  const client = new Control(origin, send);
  expect(await allPages((page) => client.catalog(page))).toMatchObject({ ok: true, value: [1, 2] });
  expect(send.mock.calls.map(([url]) => url)).toEqual([
    origin + '/v0/catalog?limit=100', origin + '/v0/catalog?limit=100&cursor=a%2Bb',
  ]);
});

it('preserves the retry delay for a bodyless rate limit', async () => {
  const send = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, {
    status: 429, headers: { 'Retry-After': '17' },
  }));
  const client = new Control('https://127.0.0.1', send);
  expect(await client.info()).toMatchObject({ kind: 'api', status: 429, code: 'rate_limited', retryAfter: 17 });
});

it('reads Retry-After as an HTTP date too, against the reply’s own Date (the server’s clock), else the device clock', async () => {
  const limited = (headers: Record<string, string>) => new Response(null, { status: 429, headers });
  const send = vi.fn<typeof fetch>()
    // The server's clock is 10 minutes behind the device's; its date is 60 s after its own Date.
    .mockResolvedValueOnce(limited({ 'Retry-After': 'Wed, 16 Dec 2026 10:01:00 GMT', Date: 'Wed, 16 Dec 2026 10:00:00 GMT' }))
    // The two obsolete forms HTTP still asks recipients to read.
    .mockResolvedValueOnce(limited({ 'Retry-After': 'Wednesday, 16-Dec-26 10:00:30 GMT', Date: 'Wed, 16 Dec 2026 10:00:00 GMT' }))
    .mockResolvedValueOnce(limited({ 'Retry-After': 'Wed Dec 16 10:00:45 2026', Date: 'Wed, 16 Dec 2026 10:00:00 GMT' }))
    // No Date: the device clock. Part of a second rounds up.
    .mockResolvedValueOnce(limited({ 'Retry-After': 'Wed, 16 Dec 2026 10:10:20 GMT' }))
    // Already past, and nonsense: no wait asked for.
    .mockResolvedValueOnce(limited({ 'Retry-After': 'Wed, 16 Dec 2026 09:00:00 GMT', Date: 'Wed, 16 Dec 2026 10:00:00 GMT' }))
    .mockResolvedValueOnce(limited({ 'Retry-After': 'soon' }));
  vi.useFakeTimers();
  try {
    vi.setSystemTime(Date.UTC(2026, 11, 16, 10, 10, 9, 500));
    const client = new Control(origin, send);
    expect(await client.info()).toMatchObject({ status: 429, retryAfter: 60 });
    expect(await client.info()).toMatchObject({ status: 429, retryAfter: 30 });
    expect(await client.info()).toMatchObject({ status: 429, retryAfter: 45 });
    expect(await client.info()).toMatchObject({ status: 429, retryAfter: 11 });
    expect((await client.info() as { retryAfter?: number }).retryAfter).toBeUndefined();
    expect((await client.info() as { retryAfter?: number }).retryAfter).toBeUndefined();
  } finally {
    vi.useRealTimers();
  }
});

it('requests coverage summaries for one or several cameras with both streams by default', async () => {
  const cam1 = '00000000-0000-4000-8000-000000000002';
  const cam2 = '00000000-0000-4000-8000-000000000003';
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(coverageSummaryFixture));
  const client = new Control(origin, send);
  const controller = new AbortController();

  const one = await client.coverageSummary(
    { cameras: cam1, start_us: 1799395200000000, end_us: 1800000000000000, resolution_us: 300000000 },
    controller.signal,
  );
  expect(one).toMatchObject({ ok: true, status: 200, value: coverageSummaryFixture });
  const [oneUrl, oneInit] = send.mock.calls[0];
  expect(oneUrl).toBe(
    `${origin}/v0/coverage?cameras=${cam1}&start_us=1799395200000000&end_us=1800000000000000&resolution_us=300000000`,
  );
  expect(oneInit?.signal).toBe(controller.signal);

  const many = await client.coverageSummary({
    cameras: `${cam1},${cam2}`,
    streams: 'main',
    start_us: 1799395200000000,
    end_us: 1800000000000000,
    resolution_us: 300000000,
  });
  expect(many).toMatchObject({ ok: true, status: 200, value: coverageSummaryFixture });
  expect(send.mock.calls[1][0]).toBe(
    `${origin}/v0/coverage?cameras=${cam1}%2C${cam2}&streams=main&start_us=1799395200000000&end_us=1800000000000000&resolution_us=300000000`,
  );
});

it.each([
  { label: 'missing items', body: { start_us: 0, end_us: 100, resolution_us: 1_000_000 } },
  { label: 'unknown stream', body: { ...coverageSummaryFixture, items: [{ ...coverageSummaryFixture.items[0], stream: 'third' }] } },
  {
    label: 'negative recorded_us',
    body: {
      ...coverageSummaryFixture,
      items: [{ ...coverageSummaryFixture.items[0], runs: [{ start_us: 0, end_us: 10, recorded_us: -1 }] }],
    },
  },
  { label: 'non-uuid camera_id', body: { ...coverageSummaryFixture, items: [{ ...coverageSummaryFixture.items[0], camera_id: 'cam-1' }] } },
])('refuses a coverage summary reply that does not match the schema ($label)', async ({ body }) => {
  const send = vi.fn<typeof fetch>().mockResolvedValue(Response.json(body));
  const client = new Control(origin, send);
  expect(await client.coverageSummary({
    cameras: '00000000-0000-4000-8000-000000000002',
    start_us: 0,
    end_us: 100,
    resolution_us: 1_000_000,
  })).toEqual({
    ok: false,
    kind: 'protocol',
    message: 'Invalid server response (HTTP 200).',
  });
});

const incidentCam1 = '00000000-0000-4000-8000-000000000002';
const incidentCam2 = '00000000-0000-4000-8000-000000000003';
const zone1 = '00000000-0000-4000-8000-000000000010';
const zone2 = '00000000-0000-4000-8000-000000000011';

it.each([
  { label: 'no filter', params: {}, query: '' },
  { label: 'one camera, newest first by default', params: { cameras: incidentCam1 }, query: `?cameras=${incidentCam1}` },
  {
    label: 'every filter, the interval, the order, the page size and the cursor',
    params: {
      cameras: `${incidentCam1},${incidentCam2}`, classes: '1,3,305', zones: `${zone1},${zone2}`, kinds: 'object,motion',
      start_us: 1799395200000000, end_us: 1799481600000000, order: 'asc' as const, limit: 100, cursor: 'opaque+/=',
    },
    query: `?cameras=${incidentCam1}%2C${incidentCam2}&classes=1%2C3%2C305&zones=${zone1}%2C${zone2}`
      + '&kinds=object%2Cmotion&start_us=1799395200000000&end_us=1799481600000000&order=asc&limit=100&cursor=opaque%2B%2F%3D',
  },
  { label: 'kinds alone', params: { kinds: 'object' }, query: '?kinds=object' },
  { label: 'absent filters left out', params: { cameras: null, classes: undefined, limit: 25 }, query: '?limit=25' },
])('requests an incidents page with $label', async ({ params, query }) => {
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(incidentsPageFixture));
  const client = new Control(origin, send);
  const controller = new AbortController();
  expect(await client.incidents(params, controller.signal))
    .toMatchObject({ ok: true, status: 200, value: incidentsPageFixture });
  expect(send.mock.calls[0][0]).toBe(`${origin}/v0/incidents${query}`);
  expect(send.mock.calls[0][1]?.signal).toBe(controller.signal);
});

it('requests one incident by its ID', async () => {
  const item = incidentsPageFixture.items[0];
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(item));
  const client = new Control(origin, send);
  const controller = new AbortController();
  expect(await client.incident(item.id, controller.signal)).toMatchObject({ ok: true, value: item });
  expect(send.mock.calls[0][0]).toBe(`${origin}/v0/incidents/${item.id}`);
  expect(send.mock.calls[0][1]?.signal).toBe(controller.signal);
});

it.each([
  {
    label: 'one camera at the finest resolution',
    params: { cameras: incidentCam1, start_us: 1800000000000000, end_us: 1800000120000000, resolution_us: 60000000 },
    query: `?cameras=${incidentCam1}&start_us=1800000000000000&end_us=1800000120000000&resolution_us=60000000`,
  },
  {
    label: 'several cameras with every filter',
    params: {
      cameras: `${incidentCam1},${incidentCam2}`, classes: '3', zones: zone1, kinds: 'motion',
      start_us: 1799395200000000, end_us: 1799481600000000, resolution_us: 86400000,
    },
    query: `?cameras=${incidentCam1}%2C${incidentCam2}&classes=3&zones=${zone1}&kinds=motion`
      + '&start_us=1799395200000000&end_us=1799481600000000&resolution_us=86400000',
  },
])('requests activity buckets for $label', async ({ params, query }) => {
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(activityFixture));
  const client = new Control(origin, send);
  expect(await client.activity(params)).toMatchObject({ ok: true, value: activityFixture });
  expect(send.mock.calls[0][0]).toBe(`${origin}/v0/activity${query}`);
});

it.each([
  {
    label: 'a range in a named zone',
    params: { from: '2026-11-01', to: '2026-11-30', tz: 'America/Boise' },
    query: '?from=2026-11-01&to=2026-11-30&tz=America%2FBoise',
  },
  {
    label: 'every filter and the server zone',
    params: { cameras: incidentCam1, classes: '1,2', zones: zone2, kinds: 'object', from: '2026-11-01', to: '2026-11-01' },
    query: `?cameras=${incidentCam1}&classes=1%2C2&zones=${zone2}&kinds=object&from=2026-11-01&to=2026-11-01`,
  },
])('requests day counts for $label', async ({ params, query }) => {
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(activityDaysFixture));
  const client = new Control(origin, send);
  const controller = new AbortController();
  expect(await client.activityDays(params, controller.signal)).toMatchObject({ ok: true, value: activityDaysFixture });
  expect(send.mock.calls[0][0]).toBe(`${origin}/v0/activity/days${query}`);
  expect(send.mock.calls[0][1]?.signal).toBe(controller.signal);
});

it('requests a camera’s tracks with their samples over a range, checked against CameraTracks', async () => {
  const send = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(cameraTracksFixture));
  const client = new Control(origin, send);
  const controller = new AbortController();
  const camera = cameraTracksFixture.camera_id;
  expect(await client.cameraTracks(camera, { start_us: 1799999995000000, end_us: 1800000015000000, samples: true }, controller.signal))
    .toMatchObject({ ok: true, value: cameraTracksFixture });
  expect(send.mock.calls[0][0]).toBe(`${origin}/v0/cameras/${camera}/tracks?start_us=1799999995000000&end_us=1800000015000000&samples=true`);
  expect(send.mock.calls[0][1]?.signal).toBe(controller.signal);
  send.mockImplementation(async () => Response.json({ ...cameraTracksFixture, tracks: [{ ...cameraTracksFixture.tracks[0], class: undefined }] }));
  expect(await client.cameraTracks(camera, { start_us: 0, end_us: 1 })).toMatchObject({ ok: false, kind: 'protocol' });
});

const refused = { ok: false, kind: 'protocol', message: 'Invalid server response (HTTP 200).' };
const pageItem = incidentsPageFixture.items[0];

it.each([
  { label: 'a page without items', call: (c: Control) => c.incidents({}), body: { next_cursor: null } },
  { label: 'a page item without a kind', call: (c: Control) => c.incidents({}),
    body: { items: [{ ...pageItem, kind: undefined }], next_cursor: null } },
  { label: 'a page item with a negative class', call: (c: Control) => c.incidents({}),
    body: { items: [{ ...pageItem, classes: [-1] }] } },
  { label: 'an incident without an id', call: (c: Control) => c.incident(pageItem.id), body: { ...pageItem, id: undefined } },
  { label: 'an incident with a fractional start', call: (c: Control) => c.incident(pageItem.id), body: { ...pageItem, start_us: 1.5 } },
  { label: 'activity without cameras', call: (c: Control) => c.activity({ start_us: 0, end_us: 1, resolution_us: 60000000 }),
    body: { start_us: 0, resolution_us: 60000000 } },
  { label: 'activity with a negative count', call: (c: Control) => c.activity({ start_us: 0, end_us: 1, resolution_us: 60000000 }),
    body: { ...activityFixture, cameras: [{ ...activityFixture.cameras[0], buckets: [{ count: -1, by_class: {}, active_us: 0, motion_us: 0 }] }] } },
  { label: 'day counts without the zone', call: (c: Control) => c.activityDays({ from: '2026-11-01', to: '2026-11-01' }),
    body: { days: activityDaysFixture.days } },
  { label: 'a day without by_camera', call: (c: Control) => c.activityDays({ from: '2026-11-01', to: '2026-11-01' }),
    body: { ...activityDaysFixture, days: [{ ...activityDaysFixture.days[0], by_camera: undefined }] } },
])('refuses $label', async ({ call, body }) => {
  const send = vi.fn<typeof fetch>().mockResolvedValue(Response.json(body));
  expect(await call(new Control(origin, send))).toEqual(refused);
});

it('asks an export with HEAD for its answer and headers, and says when the server cannot be reached', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(null, { status: 200, headers: { 'X-Gaps': '1-2', 'X-Start-Us': '1', 'X-End-Us': '9' } }))
    .mockRejectedValueOnce(new TypeError('offline'));
  const client = new Control(origin, send);
  const range = { stream: 'main', start_us: 10, end_us: 20, gaps: 'skip' } as const;
  const answer = await client.exportHead('a b', range);
  expect(answer?.status).toBe(200);
  expect(answer?.headers.get('X-Gaps')).toBe('1-2');
  const [url, request] = send.mock.calls[0];
  expect(url).toBe(origin + '/v0/cameras/a%20b/export?stream=main&start_us=10&end_us=20&gaps=skip');
  expect(request).toMatchObject({ method: 'HEAD', mode: 'same-origin', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
  expect(await client.exportHead('a b', range)).toBeNull();
});

it('lists stills’ times and fetches a still through its own send (the session’s, which hears a 401), with the signal', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ times_us: [10, 20] }))
    .mockResolvedValueOnce(Response.json({ times_us: [1.5] }))
    .mockResolvedValueOnce(new Response('x', { status: 200, headers: { 'X-Picture-Us': '20' } }))
    .mockResolvedValueOnce(Response.json({ code: 'unauthenticated', message: 'No' }, { status: 401 }))
    .mockRejectedValueOnce(new DOMException('cancelled', 'AbortError'));
  const client = new Control(origin, send);
  const signal = new AbortController().signal;
  expect(await client.pictureTimes('a b', { start_us: 0, end_us: 600, limit: 500 }, signal)).toMatchObject({ ok: true, value: { times_us: [10, 20] } });
  expect(await client.pictureTimes('a b', { start_us: 0, end_us: 600, limit: 500 })).toMatchObject({ ok: false, kind: 'protocol' });
  const [url, request] = send.mock.calls[0];
  expect(url).toBe(origin + '/v0/cameras/a%20b/pictures?start_us=0&end_us=600&limit=500');
  expect(request).toMatchObject({ signal, mode: 'same-origin', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
  expect((await client.pictureAt('a b', 20.7, signal))?.headers.get('X-Picture-Us')).toBe('20');
  const [stillUrl, stillRequest] = send.mock.calls[2];
  expect(stillUrl).toBe(origin + '/v0/cameras/a%20b/picture?at_us=20&tolerance_us=0');
  // The browser's cache may keep an exact hit: no cache mode is set.
  expect(stillRequest).toMatchObject({ signal, mode: 'same-origin', credentials: 'same-origin', redirect: 'error' });
  expect(stillRequest?.cache).toBeUndefined();
  expect((await client.pictureAt('a b', 20))?.status).toBe(401);
  expect(await client.pictureAt('a b', 20, signal)).toBeNull();
});

it('sends a camera state alone with If-Match, and a removal with its key, If-Match and no body', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ id: 'cam', version: 8, value: {} }))
    .mockResolvedValueOnce(Response.json({ footage: {}, events: {}, pictures: {}, rules: {} }))
    .mockResolvedValueOnce(Response.json({ camera_id: 'cam', version: 9, removal: {} }));
  const client = new Control(origin, send);
  await client.putCameraState('cam', 'hidden', versionTag(7));
  await client.removalCount('cam');
  await client.removeCamera('cam', 'key-1', versionTag(8));
  const [stateUrl, state] = send.mock.calls[0];
  expect(stateUrl).toBe(origin + '/v0/cameras/cam/state');
  expect(state?.method).toBe('PUT');
  expect(JSON.parse(String(state?.body))).toEqual({ state: 'hidden' });
  expect(new Headers(state?.headers).get('If-Match')).toBe('"7"');
  expect(send.mock.calls[1][0]).toBe(origin + '/v0/cameras/cam/removal');
  const [removeUrl, remove] = send.mock.calls[2];
  expect(removeUrl).toBe(origin + '/v0/cameras/cam/remove');
  expect(remove?.method).toBe('POST');
  expect(remove?.body).toBeUndefined();
  expect(new Headers(remove?.headers).get('Idempotency-Key')).toBe('key-1');
  expect(new Headers(remove?.headers).get('If-Match')).toBe('"8"');
});

it('exports the settings file at a schema, previews an import with its key and version, and imports with If-Match', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(new Response('schema_version = 2\n', { headers: { ETag: '"7"' } }))
    .mockResolvedValueOnce(Response.json({ configuration_version: 7 }))
    .mockResolvedValueOnce(new Response('', { status: 200 }))
    .mockResolvedValueOnce(Response.json({ at_us: 1 }, { status: 202 }));
  const client = new Control(origin, send);
  const abort = new AbortController();
  expect(await client.configuration(2, abort.signal)).toMatchObject({ ok: true, value: 'schema_version = 2\n' });
  expect(await client.importPreview('schema_version = 2\n', '"7"', 'key-1', abort.signal)).toMatchObject({ ok: true, value: { configuration_version: 7 } });
  expect(await client.putConfiguration('schema_version = 2\n', '"7"', abort.signal)).toMatchObject({ ok: true });
  expect(await client.recorderAction({ action: 'restart' }, 'key-2', abort.signal)).toMatchObject({ ok: true });
  const [exported, preview, imported, restart] = send.mock.calls;
  expect(exported[0]).toBe(origin + '/v0/configuration?schema=2');
  expect(exported[1]?.signal).toBe(abort.signal);
  expect(preview[0]).toBe(origin + '/v0/config/import-preview');
  expect(preview[1]).toMatchObject({ method: 'POST', body: 'schema_version = 2\n', signal: abort.signal });
  const headers = new Headers(preview[1]?.headers);
  expect([headers.get('Content-Type'), headers.get('If-Match'), headers.get('Idempotency-Key')]).toEqual(['application/toml', '"7"', 'key-1']);
  expect(imported[1]).toMatchObject({ method: 'PUT', signal: abort.signal });
  expect(new Headers(imported[1]?.headers).get('If-Match')).toBe('"7"');
  expect(restart[1]).toMatchObject({ method: 'POST', signal: abort.signal });
  expect(new Headers(restart[1]?.headers).get('Idempotency-Key')).toBe('key-2');
  // Schema 0 is the default export: no query.
  send.mockResolvedValueOnce(new Response('', { headers: { ETag: '"7"' } }));
  await client.configuration();
  expect(send.mock.calls[4][0]).toBe(origin + '/v0/configuration');
});

it('writes PUT /analysis with ?fields=timed_stills when asked and without it otherwise', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ id: 'inst', version: 2, value: {} }))
    .mockResolvedValueOnce(Response.json({ id: 'inst', version: 3, value: {} }));
  const client = new Control(origin, send);
  const body = { detector: { model: null, compute: 'ane' as const }, defaults: {} as never, timed_stills_max_bytes: 50_000_000_000 };
  await client.putAnalysis(body, '"1"', ['timed_stills']);
  await client.putAnalysis(body, '"2"', ['preview', 'timed_stills']);
  expect(send.mock.calls[0][0]).toBe(origin + '/v0/analysis?fields=timed_stills');
  expect(send.mock.calls[1][0]).toBe(origin + '/v0/analysis?fields=preview,timed_stills');
});

it('fetches GET /cameras/{id}/stills/nearest?t= and lists GET /cameras/{id}/stills for full-size timed stills', async () => {
  const send = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(new Uint8Array([1, 2]), { status: 200, headers: { 'X-Still-Us': '1000000' } }))
    .mockResolvedValueOnce(Response.json({ items: [{ time_us: 1_000_000, width: 1920, height: 1080 }], next_cursor: null }))
    .mockResolvedValueOnce(Response.json({ items: 'bad' }));
  const client = new Control(origin, send);
  const abort = new AbortController();
  const response = await client.timedStillNearest('cam-1', 1_234_567.8, abort.signal);
  expect(response?.status).toBe(200);
  expect(send.mock.calls[0][0]).toBe(origin + '/v0/cameras/cam-1/stills/nearest?t=1234567');
  expect(send.mock.calls[0][1]?.signal).toBe(abort.signal);

  const listed = await client.timedStills('cam-1', { from: 1_000_000.4, to: 2_000_000.9, limit: 1 }, abort.signal);
  expect(listed).toMatchObject({ ok: true, value: { items: [{ time_us: 1_000_000, width: 1920, height: 1080 }] } });
  expect(send.mock.calls[1][0]).toBe(origin + '/v0/cameras/cam-1/stills?from=1000000&to=2000000&limit=1');
  expect(send.mock.calls[1][1]?.signal).toBe(abort.signal);

  const bad = await client.timedStills('cam-1', { from: 1_000_000, to: 2_000_000, limit: 1 });
  expect(bad).toMatchObject({ ok: false, kind: 'protocol' });
});
