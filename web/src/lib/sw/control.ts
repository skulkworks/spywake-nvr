import type * as Api from './api';
import { valid } from './schema';

export const errorCodes = [
  'malformed', 'invalid_cursor', 'unauthenticated', 'forbidden', 'not_found',
  'conflict', 'in_use', 'last_admin', 'retired_id', 'stale_plan', 'already_issued',
  'idempotency_mismatch', 'range_gap', 'range_end', 'format_change', 'superseded',
  'plan_consumed', 'expired', 'not_searchable', 'search_unavailable', 'stale_version', 'too_large', 'invalid_value',
  'unsupported_feature', 'precondition_required', 'rate_limited', 'unavailable',
  'account_email_missing', 'account_email_unavailable', 'account_email_failed',
  'camera_disabled', 'use_remove_action', 'archive_unmapped', 'removal_in_progress', 'stale_preview',
  'camera_unavailable', 'camera_refused',
  'plus_in_use', 'plus_off', 'needs_plus', 'down_watch_not_offered', 'links_not_offered', 'share_limit',
] as const;

export type ErrorCode = typeof errorCodes[number];
/** The reason a 403 gives when a session opened from an app may not do something an ordinary sign-in may. */
export const FULL_SIGN_IN = 'full_sign_in_required';
export type Result<T> =
  | { ok: true; value: T; headers: Headers; status: number }
  | { ok: false; kind: 'api'; code: ErrorCode | 'unknown'; error: Api.ApiError; status: number; retryAfter?: number;
    /** With `format_change`: where the camera's video format changes. */
    changeUs?: number }
  | { ok: false; kind: 'network'; message: string }
  /** A reply this client cannot read. For an error reply (not 2xx) its HTTP status and Retry-After (in seconds) are kept. */
  | { ok: false; kind: 'protocol'; message: string; status?: number; retryAfter?: number };

export type Precondition = { create: true } | { match: string };
/** What a retention preview's apply answers: the items its write made (for a copy, the targets'). */
export type RetentionApplied = (Api.Item_for_Profiles_for_Array_of_ReadSetting | Api.Item_for_Template | Api.Item_for_Camera)[];
export const versionTag = (version: Api.Version) => `"${version}"`;
export const actionKey = () => crypto.randomUUID();

const segment = (id: Api.Id) => encodeURIComponent(id);

/** A field an analysis PUT writes only when it asks for it: the stills fields, what starts a recording, the full-size stills cap, and whether events can be searched. */
export type AnalysisField = 'preview' | 'record_classes' | 'timed_stills' | 'search';
/** `?fields=` for the fields asked for, or nothing when none are. */
const fieldsQuery = (fields: readonly AnalysisField[]) => (fields.length ? `?fields=${fields.join(',')}` : '');

function query(path: string, params: object) {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value != null) search.set(key, String(value));
  }
  return search.size ? `${path}?${search}` : path;
}

export function parseApiError(error: Api.ApiError): ErrorCode | 'unknown' {
  return errorCodes.find((code) => code === error.code) ?? 'unknown';
}

export function describe(result: Exclude<Result<unknown>, { ok: true }>): string {
  if (result.kind !== 'api') return result.message;
  return result.code === 'unknown' ? 'The server returned an unfamiliar error.' : result.error.message;
}

/** HTTPS, same-origin control requests. Authentication stays in the browser cookie jar. */
export class Control {
  readonly origin: string;
  private readonly send: typeof fetch;

  constructor(origin = location.origin, send: typeof fetch = fetch.bind(globalThis)) {
    const url = new URL(origin);
    if (url.protocol !== 'https:' || url.origin !== origin ||
        (typeof location !== 'undefined' && location.origin !== origin)) {
      throw new Error('Open diagnostics at the server’s HTTPS origin.');
    }
    this.origin = origin;
    this.send = send;
  }

  private async request<T>(path: string, init: RequestInit = {},
    read: (response: Response) => Promise<T> = (response) => response.json()): Promise<Result<T>> {
    let response: Response;
    try {
      response = await this.send(this.origin + '/v0' + path, {
        ...init, credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store',
      });
    } catch {
      return { ok: false, kind: 'network', message: 'The server could not be reached.' };
    }
    const retryAfter = retryAfterSeconds(response.headers.get('Retry-After'), response.headers.get('Date'));
    try {
      if (response.ok) return { ok: true, value: await read(response), headers: response.headers, status: response.status };
      const error: Api.ApiError = await response.json();
      if (typeof error.code !== 'string' || typeof error.message !== 'string') throw new Error();
      const change = Number(response.headers.get('X-Format-Change-Us'));
      return { ok: false, kind: 'api', code: parseApiError(error), error, status: response.status,
        retryAfter, ...(change > 0 && Number.isSafeInteger(change) ? { changeUs: change } : {}) };
    } catch {
      if (response.status === 429) return { ok: false, kind: 'api', code: 'rate_limited',
        error: { code: 'rate_limited', message: 'The server limited the request rate.' }, status: 429, retryAfter };
      const message = `Invalid server response (HTTP ${response.status}).`;
      if (response.ok) return { ok: false, kind: 'protocol', message };
      return { ok: false, kind: 'protocol', message, status: response.status, ...(retryAfter === undefined ? {} : { retryAfter }) };
    }
  }

  private post<T>(path: string, body: unknown, key: string, signal?: AbortSignal) {
    const headers = new Headers({ 'Idempotency-Key': key });
    if (body !== undefined) headers.set('Content-Type', 'application/json');
    return this.request<T>(path, { method: 'POST', headers, body: JSON.stringify(body), signal });
  }

  private put<T>(path: string, body: unknown, condition: Precondition, signal?: AbortSignal) {
    const headers = new Headers({ 'Content-Type': 'application/json' });
    if ('create' in condition) headers.set('If-None-Match', '*');
    else headers.set('If-Match', condition.match);
    return this.request<T>(path, { method: 'PUT', headers, body: JSON.stringify(body), signal });
  }

  private remove(path: string, match?: string, signal?: AbortSignal) {
    return this.request<Api.Deleted>(path, { method: 'DELETE', headers: match === undefined ? {} : { 'If-Match': match }, signal });
  }

  info(signal?: AbortSignal) { return this.request<Api.Info>('/info', { signal }); }
  session() { return this.request<Api.Session>('/session'); }
  status(signal?: AbortSignal) { return this.request<Api.Status>('/status', { signal }); }
  /** What only the server's computer changes (capability server.settings, admin): read when it is shown, never mirrored. */
  serverSettings(signal?: AbortSignal) { return this.request<Api.ServerSettings>('/server-settings', { signal }); }
  remoteAccess(signal?: AbortSignal) { return this.request<Api.RemoteAccess>('/remote-access', { signal }); }
  testRemoteAccess(signal?: AbortSignal) {
    return this.request<Api.RemoteAccessTest>('/remote-access/test', { method: 'POST', signal });
  }
  peerAccess(signal?: AbortSignal) { return this.request<Api.PeerAccess>('/remote-access/peer', { signal }); }
  putPeerAccess(enabled: boolean, version: number, signal?: AbortSignal) {
    return this.put<Api.PeerAccess>('/remote-access/peer', { enabled }, { match: `"${version}"` }, signal);
  }
  resetPeerAccess(version: number, signal?: AbortSignal) {
    const headers = { 'If-Match': `"${version}"` };
    return this.request<Api.PeerAccess>('/remote-access/peer/reset', { method: 'POST', headers, signal });
  }
  testPeerAccess(signal?: AbortSignal) {
    return this.request<Api.PeerTest>('/remote-access/peer/test', { method: 'POST', signal });
  }
  plus(signal?: AbortSignal) { return this.request<Api.PlusAccess>('/plus', { signal }); }
  putPlus(input: Api.PutPlus, version: number, signal?: AbortSignal) {
    return this.put<Api.PlusAccess>('/plus', input, { match: `"${version}"` }, signal);
  }
  removePlus(version: number, signal?: AbortSignal) {
    return this.request<Api.PlusAccess>('/plus', { method: 'DELETE', headers: { 'If-Match': `"${version}"` }, signal });
  }
  downWatch(signal?: AbortSignal) { return this.request<Api.DownWatch>('/down-watch', { signal }); }
  putDownWatch(input: Api.PutDownWatch, version: number, signal?: AbortSignal) {
    return this.put<Api.DownWatch>('/down-watch', input, { match: `"${version}"` }, signal);
  }
  /** Clips sent with a link: one's own, for an administrator everybody's (capability server.clip_links.list.v1). */
  clipLinks(signal?: AbortSignal) { return this.request<Api.ClipLinks>('/clip-links', { signal }); }
  /** Makes a link for a clip (capability server.clip_links.v1). The same key again answers the same link. */
  sendClip(input: Api.NewClipLink, key: string, signal?: AbortSignal) { return this.post<Api.ClipLink>('/clip-links', input, key, signal); }
  /** Ends a link, or stops making it. */
  endClipLink(id: Api.Id, signal?: AbortSignal) {
    return this.request<void>('/clip-links/' + segment(id), { method: 'DELETE', signal }, async () => undefined);
  }
  ownName(signal?: AbortSignal) { return this.request<Api.OwnName>('/own-name', { signal }); }
  /** Whether a name can be had. Changes nothing. */
  checkOwnName(name: string, signal?: AbortSignal) {
    const headers = { 'Content-Type': 'application/json' };
    return this.request<Api.OwnNameCheck>('/own-name/check', { method: 'POST', headers, body: JSON.stringify({ name } satisfies Api.PutOwnName), signal });
  }
  putOwnName(name: string, version: number, signal?: AbortSignal) {
    return this.put<Api.OwnName>('/own-name', { name } satisfies Api.PutOwnName, { match: `"${version}"` }, signal);
  }
  giveUpOwnName(version: number, signal?: AbortSignal) {
    return this.request<Api.OwnName>('/own-name', { method: 'DELETE', headers: { 'If-Match': `"${version}"` }, signal });
  }
  putRemoteAccess(enabled: boolean, version: number, signal?: AbortSignal) {
    return this.put<Api.RemoteAccess>('/remote-access', { enabled }, { match: `"${version}"` }, signal);
  }
  putOutsideAccess(input: Api.PutRemoteAccess, version: number, signal?: AbortSignal) {
    return this.put<Api.RemoteAccess>('/remote-access', input, { match: `"${version}"` }, signal);
  }
  private remoteNameAction<T>(path: string, body: unknown, version: number, signal?: AbortSignal) {
    const headers = new Headers({ 'Content-Type': 'application/json', 'If-Match': `"${version}"` });
    return this.request<T>(path, { method: 'POST', headers, body: JSON.stringify(body), signal });
  }
  remoteRecoveryCode(replace: boolean, version: number, signal?: AbortSignal) {
    return this.remoteNameAction<Api.RemoteRecoveryCode>('/remote-access/recovery-code', { replace }, version, signal);
  }
  rebindRemoteAccess(input: Api.RebindRemoteName, version: number, signal?: AbortSignal) {
    return this.remoteNameAction<Api.ReboundRemoteAccess>('/remote-access/rebind', input, version, signal);
  }
  logout() { return this.request('/logout', { method: 'POST' }, async () => undefined); }
  /** A visit to a demo server, which needs no account. Any other server has no such address. */
  startVisit() {
    return this.request<Api.IssuedToken>('/visits', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ delivery: 'cookie' } satisfies Api.StartVisit),
      signal: AbortSignal.timeout(15_000),
    });
  }
  redeem(input: Omit<Api.Redeem, 'delivery'>, key = actionKey()) {
    return this.post<Api.IssuedToken>('/pairings/redeem', { code: input.code, name: input.name, delivery: 'cookie' }, key);
  }
  private account<T>(path: string, method: 'PUT' | 'POST', body?: unknown, read?: (response: Response) => Promise<T>) {
    const headers = body === undefined ? undefined : { 'Content-Type': 'application/json' };
    return this.request<T>(path, { method, headers, body: JSON.stringify(body) }, read);
  }
  passwordSignIn(input: Omit<Api.PasswordSignIn, 'delivery'>) {
    return this.account<Api.IssuedToken | Api.SignInChallenge>('/sign-in', 'POST', { ...input, delivery: 'cookie' });
  }
  redeemLocalTicket(ticket: string, name: string) {
    return this.request('/sign-in/local-ticket', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ticket, name } satisfies Api.RedeemLocalTicket),
      signal: AbortSignal.timeout(10_000),
    }, async () => undefined);
  }
  verifySignIn(input: Api.VerifySignIn) {
    return this.account<Api.IssuedToken>('/sign-in/verify', 'POST', input);
  }
  forgotPassword(email: string) {
    return this.account('/password/forgot', 'POST', { email } satisfies Api.ForgotPassword, async () => undefined);
  }
  completePassword(input: Api.CompletePassword) {
    return this.account<Api.IssuedToken>('/password/complete', 'POST', input);
  }
  setPassword(id: Api.Id, password: string) {
    return this.account('/users/' + segment(id) + '/password', 'PUT', { password } satisfies Api.SetPassword, async () => undefined);
  }
  sendSetupEmail(id: Api.Id) {
    return this.account('/users/' + segment(id) + '/password/setup', 'POST', undefined, async () => undefined);
  }
  setAccountEmail(channel_id: Api.Id | null) {
    return this.account('/server-settings/account-email', 'PUT', { channel_id } satisfies Api.AccountEmailSender, async () => undefined);
  }
  issuePairing(input: Api.IssuePairing, key: string = actionKey(), signal?: AbortSignal) {
    return this.post<Api.Invitation>('/pairings', input, key, signal);
  }
  issueKey(input: Api.IssueKey, key: string = actionKey(), signal?: AbortSignal) { return this.post<Api.IssuedToken>('/keys', input, key, signal); }
  revokeKey(id: Api.Id, signal?: AbortSignal) { return this.remove('/keys/' + segment(id), undefined, signal); }
  revokeDevice(id: Api.Id, signal?: AbortSignal) { return this.remove('/devices/' + segment(id), undefined, signal); }

  catalog(page: Api.PageQuery = {}) { return this.request<Api.Page_for_Item_for_Catalog>(query('/catalog', page)); }
  snapshot(page: Api.PageQuery = {}) { return this.request<Api.Snapshot>(query('/snapshot', page)); }
  devices(page: Api.PageQuery = {}, signal?: AbortSignal) { return this.request<Api.Page_for_Item_for_PrincipalToken>(query('/devices', page), { signal }); }
  keys(page: Api.PageQuery = {}, signal?: AbortSignal) { return this.request<Api.Page_for_Item_for_PrincipalToken>(query('/keys', page), { signal }); }

  cameras(page: Api.PageQuery = {}) { return this.request<Api.Page_for_Item_for_Camera>(query('/cameras', page)); }
  camera(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Camera>('/cameras/' + segment(id), { signal }); }
  putCamera(id: Api.Id, body: Api.PutCamera, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Camera>('/cameras/' + segment(id), body, condition, signal);
  }
  /** Capability camera.states: sets a camera's state against its ETag (`PUT /cameras/{id}/state`). */
  putCameraState(id: Api.Id, state: Api.CameraState, match: string, signal?: AbortSignal) {
    return this.request<Api.Item_for_Camera>(`/cameras/${segment(id)}/state`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json', 'If-Match': match }, body: JSON.stringify({ state } satisfies Api.PutCameraState), signal,
    });
  }
  /** Capability camera.states: what removing the camera would delete, counted now (`GET /cameras/{id}/removal`). */
  removalCount(id: Api.Id, signal?: AbortSignal) {
    return this.request<Api.RemovalCount>(`/cameras/${segment(id)}/removal`, { signal });
  }
  /**
   * Capability camera.states: removes the camera (`POST /cameras/{id}/remove`, empty body). A first removal always
   * sends If-Match; a retry with the same Idempotency-Key replays the stored receipt when the first one committed.
   */
  removeCamera(id: Api.Id, key: string, match: string, signal?: AbortSignal) {
    return this.request<Api.Removed>(`/cameras/${segment(id)}/remove`, {
      method: 'POST', headers: { 'Idempotency-Key': key, 'If-Match': match }, signal,
    });
  }
  /** Capability camera.order: an admin's whole camera order with its version (a hash of the list, compared only for equality). */
  cameraOrder(signal?: AbortSignal) { return this.request<Api.Item_for_CameraOrder>('/camera-order', { signal }); }
  /** Capability camera.order: replaces the whole order (admin, If-Match); the answer is the canonical list. */
  putCameraOrder(body: Api.PutCameraOrder, match: string, signal?: AbortSignal) {
    return this.request<Api.Item_for_CameraOrder>('/camera-order', {
      method: 'PUT', headers: { 'Content-Type': 'application/json', 'If-Match': match }, body: JSON.stringify(body), signal,
    });
  }
  zone(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Zone>('/zones/' + segment(id), { signal }); }
  /** Creates (`{ create: true }`, If-None-Match: *) or replaces (If-Match) a zone; the answer is the zone as stored. */
  putZone(id: Api.Id, body: Api.PutZone, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Zone>('/zones/' + segment(id), body, condition, signal);
  }
  deleteZone(id: Api.Id, match: string, signal?: AbortSignal) {
    return this.request<Api.Deleted>('/zones/' + segment(id), { method: 'DELETE', headers: { 'If-Match': match }, signal });
  }
  mask(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Mask>('/masks/' + segment(id), { signal }); }
  /** Creates (`{ create: true }`, If-None-Match: *) or replaces (If-Match) a mask; the answer is the mask as stored. */
  putMask(id: Api.Id, body: Api.PutMask, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Mask>('/masks/' + segment(id), body, condition, signal);
  }
  deleteMask(id: Api.Id, match: string, signal?: AbortSignal) {
    return this.request<Api.Deleted>('/masks/' + segment(id), { method: 'DELETE', headers: { 'If-Match': match }, signal });
  }
  /** The installation's analysis settings (admin): detector, installed models, the camera defaults, the stills space. */
  analysis(signal?: AbortSignal) { return this.request<Api.Item_for_AnalysisSettings>('/analysis', { signal }); }
  /**
   * Replaces the installation's analysis settings (admin, If-Match). `fields` opts in to the fields the server writes
   * only on request (`?fields=`): `preview`, the stills fields (capability analysis.preview), and `record_classes`,
   * what starts a recording (capability analysis.record_classes); the server keeps any not asked for.
   */
  putAnalysis(body: Api.PutAnalysisSettings, match: string, fields: readonly AnalysisField[], signal?: AbortSignal) {
    return this.put<Api.Item_for_AnalysisSettings>('/analysis' + fieldsQuery(fields), body, { match }, signal);
  }
  /** A camera's own analysis values (admin): the overrides only, sparse over the defaults. */
  cameraAnalysis(id: Api.Id, signal?: AbortSignal) {
    return this.request<Api.Item_for_CameraAnalysis>(`/cameras/${segment(id)}/analysis`, { signal });
  }
  /** Replaces a camera's own analysis values (admin, If-Match); `fields` opts in as for `putAnalysis`. */
  putCameraAnalysis(id: Api.Id, body: Api.PutCameraAnalysis, match: string, fields: readonly AnalysisField[], signal?: AbortSignal) {
    return this.put<Api.Item_for_CameraAnalysis>(`/cameras/${segment(id)}/analysis${fieldsQuery(fields)}`, body, { match }, signal);
  }
  /** A camera's own sound settings, read from the camera (admin, capability cameras.sound_levels): those it has. */
  soundLevels(id: Api.Id, signal?: AbortSignal) { return this.request<Api.SoundLevels>(`/cameras/${segment(id)}/sound-levels`, { signal }); }
  /** Changes one of them on the camera; the answer is that one as the camera has it then. */
  putSoundLevel(id: Api.Id, change: Api.SoundLevels) {
    return this.request<Api.SoundLevels>(`/cameras/${segment(id)}/sound-levels`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(change),
    });
  }
  /** Where a stream has recorded sound, at most seven days at a time (capability media.sound.recorded, the rights to play the camera back and to hear it). */
  soundCoverage(id: Api.Id, range: Api.SoundCoverageQuery, signal?: AbortSignal) {
    return this.request<Api.SoundCoverage>(query(`/cameras/${segment(id)}/sound/coverage`, range), { signal });
  }
  /** Deletes the sound recorded so far, of both streams, and keeps the video (admin). Answered before it is done. */
  deleteSound(id: Api.Id, key: string) {
    return this.request<void>(`/cameras/${segment(id)}/sound/delete`, { method: 'POST', headers: { 'Idempotency-Key': key } }, async () => {});
  }
  /** Who has talked through a camera in the last 90 days, newest first (admin, capability camera.talk). */
  talks(id: Api.Id, page: Api.PageQuery = {}, signal?: AbortSignal) {
    return this.request<Api.Page_for_Talk>(query(`/cameras/${segment(id)}/talks`, page), { signal });
  }
  /** Asks a camera now whether it has a speaker, without a sound (admin). Up to half a minute with one that doesn't answer. */
  checkSpeaker(id: Api.Id, signal?: AbortSignal) { return this.request<Api.SpeakerHealth>(`/cameras/${segment(id)}/speaker/check`, { method: 'POST', signal }); }
  health(id: Api.Id) { return this.request<Api.Item_for_Health>(`/cameras/${segment(id)}/health`); }
  coverage(id: Api.Id, range: Api.RangeQuery, page: Api.PageQuery = {}, signal?: AbortSignal) {
    return this.request<Api.Page_for_Range>(query(`/cameras/${segment(id)}/coverage`, { ...range, ...page }), { signal });
  }
  coverageSummary(params: Api.CoverageSummaryQuery, signal?: AbortSignal) {
    return this.request<Api.CoverageSummary>(query('/coverage', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('CoverageSummary', value)) throw new Error();
      return value as Api.CoverageSummary;
    });
  }
  /** One page of GET /incidents (capability analysis.v1), checked against `IncidentPage`. */
  incidents(params: Api.IncidentsQuery, signal?: AbortSignal) {
    return this.request<Api.IncidentPage>(query('/incidents', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('IncidentPage', value)) throw new Error();
      return value as Api.IncidentPage;
    });
  }
  /** One page of GET /movement (capability incidents.area), checked against `MovementPage`. */
  movement(params: Api.MovementQuery, signal?: AbortSignal) {
    return this.request<Api.MovementPage>(query('/movement', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('MovementPage', value)) throw new Error();
      return value as Api.MovementPage;
    });
  }
  /** One page of GET /incidents/search (capability incidents.search), best match first, checked against `IncidentSearchPage`. */
  searchIncidents(params: Api.IncidentSearchQuery, signal?: AbortSignal) {
    return this.request<Api.IncidentSearchPage>(query('/incidents/search', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('IncidentSearchPage', value)) throw new Error();
      return value as Api.IncidentSearchPage;
    });
  }
  /** One incident (capability analysis.v1), checked against `IncidentItem`. */
  incident(id: Api.Id, signal?: AbortSignal) {
    return this.request<Api.IncidentItem>('/incidents/' + segment(id), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('IncidentItem', value)) throw new Error();
      return value as Api.IncidentItem;
    });
  }
  /** Tries a change on a day that has been (capability analysis.trials.v1, admin). It changes nothing. */
  startTrial(body: Api.NewTrial, signal?: AbortSignal) { return this.post<Api.Trial>('/trials', body, actionKey(), signal); }
  /** A trial as it is now: one that looks at the day's video goes on changing (capability analysis.checks.v1). */
  trial(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Trial>(`/trials/${segment(id)}`, { signal }); }
  /** Pauses a trial's look at the day's video, or lets it go on. */
  pauseTrial(id: Api.Id, paused: boolean) {
    const headers = { 'Content-Type': 'application/json', 'Idempotency-Key': actionKey() };
    return this.request<Api.Trial>(`/trials/${segment(id)}/paused`, { method: 'PUT', headers, body: JSON.stringify(paused) });
  }
  /** Cancels a trial's look at the day's video, or forgets a trial. */
  forgetTrial(id: Api.Id) {
    return this.request<void>(`/trials/${segment(id)}`, { method: 'DELETE', headers: { 'Idempotency-Key': actionKey() } }, async () => undefined);
  }
  /** Where the picture of an event is that only a look at the video found. */
  trialPicture(id: Api.Id, picture: Api.Id) { return `${this.origin}/v0/trials/${segment(id)}/pictures/${segment(picture)}`; }
  /** A page of a trial's events or alerts. */
  trialEvents(id: Api.Id, params: Api.TrialEventsQuery, signal?: AbortSignal) {
    return this.request<Api.TrialEvents>(query(`/trials/${segment(id)}/events`, params), { signal });
  }
  /** Every look again at kept video, and one worth offering (capability analysis.reruns.v1, admin). */
  looksAgain(signal?: AbortSignal) { return this.request<Api.Reruns>('/reruns', { signal }); }
  /** Which days have kept video to look at again: one camera's, or every camera's. */
  keptVideo(cameraId: Api.Id | null, signal?: AbortSignal) {
    return this.request<Api.RerunVideo>(query('/reruns/video', { camera_id: cameraId ?? undefined }), { signal });
  }
  /** Looks again at kept video in the background; what it finds is added to the events. */
  lookAgain(body: Api.NewRerun, signal?: AbortSignal) { return this.post<Api.Rerun>('/reruns', body, actionKey(), signal); }
  /** Pauses a look again, or lets it go on. */
  pauseLook(id: Api.Id, paused: boolean) {
    const headers = { 'Content-Type': 'application/json', 'Idempotency-Key': actionKey() };
    return this.request<Api.Rerun>(`/reruns/${segment(id)}/paused`, { method: 'PUT', headers, body: JSON.stringify(paused) });
  }
  /** Ends a look again; what it added stays. */
  stopLook(id: Api.Id) { return this.post<Api.Rerun>(`/reruns/${segment(id)}/stop`, null, actionKey()); }
  /** Ends a look again and takes away the events it added. */
  takeLookAway(id: Api.Id) {
    return this.request<void>(`/reruns/${segment(id)}`, { method: 'DELETE', headers: { 'Idempotency-Key': actionKey() } }, async () => undefined);
  }
  /** Has no look again offered with this model any more. */
  declineLook(model: string) {
    const headers = { 'Content-Type': 'application/json', 'Idempotency-Key': actionKey() };
    return this.request<void>('/reruns/declined', { method: 'PUT', headers, body: JSON.stringify(model) }, async () => undefined);
  }
  /** One track without its samples (capability analysis.v1), checked against `TrackDetail`. */
  track(id: Api.Id, signal?: AbortSignal) {
    return this.request<Api.TrackDetail>(query('/tracks/' + segment(id), { samples: false }), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('TrackDetail', value)) throw new Error();
      return value as Api.TrackDetail;
    });
  }
  /**
   * Every track of a camera with a sample in [start_us, end_us), with those samples when `samples` (capability
   * analysis.v1, the playback grant), checked against `CameraTracks`.
   */
  cameraTracks(id: Api.Id, params: Api.CameraTracksQuery, signal?: AbortSignal) {
    return this.request<Api.CameraTracks>(query(`/cameras/${segment(id)}/tracks`, params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('CameraTracks', value)) throw new Error();
      return value as Api.CameraTracks;
    });
  }
  /** Incident buckets per camera over an interval (capability analysis.v1), checked against `Activity`. */
  activity(params: Api.ActivityQuery, signal?: AbortSignal) {
    return this.request<Api.Activity>(query('/activity', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('Activity', value)) throw new Error();
      return value as Api.Activity;
    });
  }
  /** Incident counts per local day (capability analysis.v1), checked against `ActivityDays`. */
  activityDays(params: Api.ActivityDaysQuery, signal?: AbortSignal) {
    return this.request<Api.ActivityDays>(query('/activity/days', params), { signal }, async (res) => {
      const value: unknown = await res.json();
      if (!valid('ActivityDays', value)) throw new Error();
      return value as Api.ActivityDays;
    });
  }
  /**
   * An export's answer without the clip: HEAD gives the status and headers GET would give (api.md, "Methods"), so
   * `X-Gaps` and the exported interval are known, or the refusal's status, before a download. Its body is empty: a
   * refusal's code is in `X-Error-Code`, and a format change's place in `X-Format-Change-Us`. Null when the server
   * could not be reached.
   */
  async exportHead(id: Api.Id, range: Api.ExportQuery): Promise<{ status: number; headers: Headers } | null> {
    try {
      const response = await this.send(this.origin + '/v0' + `/cameras/${segment(id)}/export` + query('', range), {
        method: 'HEAD', credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store',
      });
      return { status: response.status, headers: response.headers };
    } catch {
      return null;
    }
  }

  /** The times of a camera's stored stills in [start_us, end_us), ascending (capability analysis.v1). */
  pictureTimes(id: Api.Id, params: { start_us: number; end_us: number; limit: number }, signal?: AbortSignal) {
    return this.request<{ times_us: number[] }>(query(`/cameras/${segment(id)}/pictures`, params), { signal }, async (res) => {
      const value = (await res.json()) as { times_us?: unknown };
      if (!Array.isArray(value.times_us) || !value.times_us.every((t) => Number.isSafeInteger(t))) throw new Error();
      return { times_us: value.times_us as number[] };
    });
  }
  /**
   * The stored still at exactly `atUs` (capability analysis.v1): the answer as it came (its time in
   * `X-Picture-Us`), or null when the server could not be reached or the request was cancelled. The browser's own
   * cache is used: the server lets it keep an exact hit for a week.
   */
  async pictureAt(id: Api.Id, atUs: number, signal?: AbortSignal): Promise<Response | null> {
    try {
      return await this.send(this.origin + '/v0' + query(`/cameras/${segment(id)}/picture`, { at_us: Math.floor(atUs), tolerance_us: 0 }), {
        credentials: 'same-origin', mode: 'same-origin', redirect: 'error', signal,
      });
    } catch {
      return null;
    }
  }
  /** Lists stored full-size timed stills in [from, to), oldest first (capability stills.timed). */
  timedStills(id: Api.Id, params: { from: number; to: number; limit?: number }, signal?: AbortSignal) {
    return this.request<Api.Page_for_TimedStill>(
      query(`/cameras/${segment(id)}/stills`, { from: Math.floor(params.from), to: Math.floor(params.to), limit: params.limit ?? 1 }),
      { signal },
      async (res) => {
        const value = (await res.json()) as { items?: unknown; next_cursor?: unknown };
        if (!Array.isArray(value.items)) throw new Error();
        return {
          items: value.items as Api.TimedStill[],
          next_cursor: typeof value.next_cursor === 'string' ? value.next_cursor : null,
        };
      },
    );
  }
  /**
   * The full-size timed still nearest `tUs` (capability stills.timed): the answer as it came (its time in
   * `X-Still-Us`), or null when the server could not be reached or the request was cancelled.
   */
  async timedStillNearest(id: Api.Id, tUs: number, signal?: AbortSignal): Promise<Response | null> {
    try {
      return await this.send(this.origin + '/v0' + query(`/cameras/${segment(id)}/stills/nearest`, { t: Math.floor(tUs) }), {
        credentials: 'same-origin', mode: 'same-origin', redirect: 'error', signal,
      });
    } catch {
      return null;
    }
  }

  /**
   * A part of the recorded picture at `atUs`, enlarged by the server (capability cameras.enhance): the answer as it came (the
   * part it used in `X-Enhanced-Part`, the picture's time in `X-Picture-Us`), or null when the server could not be reached or
   * the request was cancelled.
   */
  async enhanced(id: Api.Id, params: Api.EnhancedQuery, signal?: AbortSignal): Promise<Response | null> {
    try {
      return await this.send(this.origin + '/v0' + query(`/cameras/${segment(id)}/enhanced`, params), {
        credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store', signal,
      });
    } catch {
      return null;
    }
  }

  /**
   * The same for `part`, a JPEG file cut out of a live picture that isn't recorded (capability cameras.enhance_sent): `params`
   * say where in the picture it was and when that was taken.
   */
  async enhancedSent(id: Api.Id, params: Api.EnhancedQuery, part: Blob, signal?: AbortSignal): Promise<Response | null> {
    try {
      return await this.send(this.origin + '/v0' + query(`/cameras/${segment(id)}/enhanced`, params), {
        method: 'POST', headers: { 'Content-Type': 'image/jpeg' }, body: part,
        credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store', signal,
      });
    } catch {
      return null;
    }
  }

  /** Switches between Home and Away; `now` starts Away at once. The last one to press wins, so there is no If-Match. */
  putMode(body: Api.PutMode, signal?: AbortSignal) {
    return this.request<Api.Item_for_ModeState>('/mode', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal });
  }
  /** The last switches, newest first (admin). */
  modeSwitches(page: { limit?: number; cursor?: string } = {}, signal?: AbortSignal) {
    return this.request<Api.Page_for_ModeSwitch>(query('/mode/switches', page), { signal });
  }
  viewing(signal?: AbortSignal) { return this.request<Api.Item_for_Viewing>('/viewing', { signal }); }
  putViewing(body: Api.PutViewing, match: string, signal?: AbortSignal) {
    return this.put<Api.Item_for_Viewing>('/viewing', body, { match }, signal);
  }
  defaults(signal?: AbortSignal) { return this.request<Api.Item_for_Profiles_for_Array_of_ReadSetting>('/defaults', { signal }); }
  putDefaults(body: Api.PutProfiles_for_Array_of_Setting, match: string, signal?: AbortSignal) {
    return this.put<Api.Item_for_Profiles_for_Array_of_ReadSetting>('/defaults', body, { match }, signal);
  }
  template(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Template>('/templates/' + segment(id), { signal }); }
  putTemplate(id: Api.Id, body: Api.PutTemplate, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Template>('/templates/' + segment(id), body, condition, signal);
  }
  deleteTemplate(id: Api.Id, match: string, signal?: AbortSignal) { return this.remove('/templates/' + segment(id), match, signal); }
  /**
   * Capability retention.preview: what the clean-up would delete after a change that may shorten retention, writing
   * nothing (`POST /retention-previews`, admin, Idempotency-Key). 429 while the server is busy estimating others.
   */
  retentionPreview(body: Api.RetentionChange, key: string, signal?: AbortSignal) {
    return this.post<Api.RetentionPreview>('/retention-previews', body, key, signal);
  }
  /**
   * Capability retention.preview: makes the previewed change through its write (`POST /retention-previews/{id}/apply`,
   * no body, Idempotency-Key). 409 `stale_preview` when what the person decided on has changed; 404 once it expired.
   */
  applyRetention(id: Api.Id, key: string, signal?: AbortSignal) {
    return this.request<RetentionApplied>(`/retention-previews/${segment(id)}/apply`, {
      method: 'POST', headers: { 'Idempotency-Key': key }, signal,
    });
  }

  storage(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Storage>('/storage/' + segment(id), { signal }); }
  putStorage(id: Api.Id, body: Api.PutStorage, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Storage>('/storage/' + segment(id), body, condition, signal);
  }
  backup(signal?: AbortSignal) { return this.request<Api.Item_for_BackupSettings>('/backup', { signal }); }
  putBackup(body: Api.BackupSettings, match: string, signal?: AbortSignal) {
    return this.put<Api.Item_for_BackupSettings>('/backup', body, { match }, signal);
  }
  backupPlace(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_BackupPlace>('/backup-places/' + segment(id), { signal }); }
  putBackupPlace(id: Api.Id, body: Api.PutBackupPlace, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_BackupPlace>('/backup-places/' + segment(id), body, condition, signal);
  }
  deleteBackupPlace(id: Api.Id, match: string, signal?: AbortSignal) { return this.remove('/backup-places/' + segment(id), match, signal); }
  /** Tries a place again at once, with `newFolder` in place of one that is gone from its disk. */
  tryBackupPlace(id: Api.Id, newFolder: boolean, key: string, signal?: AbortSignal) {
    return this.request<Api.BackupPlaceStatus>(`/backup-places/${segment(id)}/try`, {
      method: 'POST', headers: { 'Idempotency-Key': key, 'Content-Type': 'application/json' },
      body: JSON.stringify({ new_folder: newFolder } satisfies Api.TryBackupPlace), signal,
    });
  }
  /** Tries online storage out, before it is saved or with the key the server has. It takes a while: the line's speed is measured. */
  testBackupPlace(id: Api.Id, body: Api.TestBackupPlace, key: string, signal?: AbortSignal) {
    return this.post<Api.BackupPlaceTest>(`/backup-places/${segment(id)}/test`, body, key, signal);
  }
  /** Makes a backup key, answered once. Nothing uses it before `confirmBackupKey`. */
  newBackupKey(key: string, signal?: AbortSignal) { return this.post<Api.BackupKey>('/backup-key', undefined, key, signal); }
  confirmBackupKey(last: string, key: string, signal?: AbortSignal) {
    return this.post<Api.BackupKeyMade>('/backup-key/confirm', { last } satisfies Api.ConfirmBackupKey, key, signal);
  }
  deleteStorage(id: Api.Id, match: string, signal?: AbortSignal) { return this.remove('/storage/' + segment(id), match, signal); }

  credential(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_Credential>('/credentials/' + segment(id), { signal }); }
  putCredential(id: Api.Id, body: Api.PutCredential, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_Credential>('/credentials/' + segment(id), body, condition, signal);
  }

  users(page: Api.PageQuery = {}) { return this.request<Api.Page_for_Item_for_User>(query('/users', page)); }
  user(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_User>('/users/' + segment(id), { signal }); }
  putUser(id: Api.Id, body: Api.PutUser, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_User>('/users/' + segment(id), body, condition, signal);
  }
  deleteUser(id: Api.Id, match: string, signal?: AbortSignal) { return this.remove('/users/' + segment(id), match, signal); }

  notificationRule(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_NotificationRule>('/notification-rules/' + segment(id), { signal }); }
  putNotificationRule(id: Api.Id, body: Api.NotificationRule, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_NotificationRule>('/notification-rules/' + segment(id), body, condition, signal);
  }
  deleteNotificationRule(id: Api.Id, match: string, signal?: AbortSignal) {
    return this.remove('/notification-rules/' + segment(id), match, signal);
  }
  notificationChannel(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_NotificationChannel>('/notification-channels/' + segment(id), { signal }); }
  /** A channel write: without `settings` it keeps the stored receiver; with them it replaces the whole receiver. */
  putNotificationChannel(id: Api.Id, body: Api.PutNotificationChannel, condition: Precondition, signal?: AbortSignal) {
    return this.put<Api.Item_for_NotificationChannel>('/notification-channels/' + segment(id), body, condition, signal);
  }
  deleteNotificationChannel(id: Api.Id, match: string, signal?: AbortSignal) {
    return this.remove('/notification-channels/' + segment(id), match, signal);
  }
  /** Sends one test through the channel; a repeat with the same key answers the first outcome without sending again. */
  testNotificationChannel(id: Api.Id, key: string, signal?: AbortSignal) {
    return this.request<Api.ChannelTestResult>(`/notification-channels/${segment(id)}/test`, {
      method: 'POST', headers: { 'Idempotency-Key': key, 'Content-Type': 'application/json' },
      body: JSON.stringify({} satisfies Api.ChannelTest), signal,
    });
  }
  notificationDeliveries(params: Api.DeliveriesQuery = {}, signal?: AbortSignal) {
    return this.request<Api.NotificationDeliveries>(query('/notification-deliveries', params), { signal });
  }

  /** The settings file at `schema` (0, 1 with `camera.states`, 2 with `viewing.v1`), with its version as the ETag. */
  configuration(schema = 0, signal?: AbortSignal) {
    return this.request(schema ? `/configuration?schema=${schema}` : '/configuration', { signal }, (res) => res.text());
  }
  putConfiguration(body: string, match: string, signal?: AbortSignal) {
    return this.request('/configuration', {
      method: 'PUT', headers: { 'Content-Type': 'application/toml', 'If-Match': match }, body, signal,
    }, (res) => res.text());
  }
  /** What importing `body` would change, against the version `match`, writing nothing (capability `config.import_preview`). */
  importPreview(body: string, match: string, key: string, signal?: AbortSignal) {
    return this.request<Api.ImportPreview>('/config/import-preview', {
      method: 'POST', headers: { 'Content-Type': 'application/toml', 'If-Match': match, 'Idempotency-Key': key }, body, signal,
    });
  }

  recorderAction(body: Api.RecorderCommand, key: string = actionKey(), signal?: AbortSignal) { return this.post<Api.Status>('/recorder/actions', body, key, signal); }
  discover(body: Api.Discover, key = actionKey()) { return this.post<Api.Item_for_Discovery>('/discoveries', body, key); }
  discovery(id: Api.Id) { return this.request<Api.Item_for_Discovery>('/discoveries/' + segment(id)); }
  addCandidates(id: Api.Id, body: Api.AddCandidates, key = actionKey()) {
    return this.post<Api.AddedCamera[]>(`/discoveries/${segment(id)}/add`, body, key);
  }
  copySettings(body: Api.CopySettings, key: string = actionKey(), signal?: AbortSignal) { return this.post<Api.Item_for_Camera[]>('/settings/copy', body, key, signal); }
  planVideo(body: Api.PutPlanVideo, key: string = actionKey(), signal?: AbortSignal) {
    return this.post<Api.Item_for_VideoPlan>('/video-plans', body, key, signal);
  }
  videoPlan(id: Api.Id, signal?: AbortSignal) { return this.request<Api.Item_for_VideoPlan>('/video-plans/' + segment(id), { signal }); }
  applyVideoPlan(id: Api.Id, key: string = actionKey(), signal?: AbortSignal) {
    return this.post<Api.Item_for_VideoPlan>(`/video-plans/${segment(id)}/apply`, undefined, key, signal);
  }
  /**
   * Capability video.save_own: saves the plan's applied values as `cameraId`'s own after a person reviewed a save that
   * met a change elsewhere (`changed_since`), against the camera `version` they reviewed (If-Match).
   */
  saveOwnVideoPlan(id: Api.Id, cameraId: Api.Id, version: number, key: string = actionKey(), signal?: AbortSignal) {
    return this.request<Api.Item_for_VideoPlan>(`/video-plans/${segment(id)}/save-own`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'Idempotency-Key': key, 'If-Match': `"${version}"` },
      body: JSON.stringify({ camera_id: cameraId } satisfies Api.SaveOwnVideo),
      signal,
    });
  }

  events(resume: Api.Resume) {
    return this.socket(query('/events', resume), 'sw.events.v0');
  }
  media(connection: Api.MediaConnection, initial: Api.Subscriptions) {
    const json = JSON.stringify(initial);
    const path = query('/media', { ...connection, initial: json });
    if (new TextEncoder().encode(json).length > 4096 || path.length + 3 > 16_384) {
      throw new RangeError('Initial subscriptions exceed the upgrade limit.');
    }
    return this.socket(path, 'sw.media.v0');
  }

  /** The socket to talk through a camera's speaker (docs/api.md, Talk). Opening it does nothing at the camera. */
  talk(id: Api.Id) { return this.socket(`/cameras/${segment(id)}/talk`, 'sw.talk.v0'); }

  private socket(path: string, protocol: string) {
    return new WebSocket('wss:' + this.origin.slice(6) + '/v0' + path, protocol);
  }
}

/** Keep the original filters and page size when supplying the next cursor. */
export async function allPages<T>(read: (page: Api.PageQuery) => Promise<Result<{ items: T[]; next_cursor?: string | null }>>,
  limit = 100): Promise<Result<T[]>> {
  const items: T[] = [];
  let cursor: string | null | undefined;
  const seen = new Set<string>();
  do {
    const result = await read({ limit, cursor });
    if (!result.ok) return result;
    items.push(...result.value.items);
    cursor = result.value.next_cursor;
    if (!cursor) return { ...result, value: items };
    if (seen.has(cursor)) break;
    seen.add(cursor);
  } while (cursor);
  return { ok: false, kind: 'protocol', message: 'The server repeated a pagination cursor.' };
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/**
 * An HTTP-date (RFC 9110 §5.6.7) as milliseconds since the epoch: the preferred IMF-fixdate and the two obsolete forms
 * (RFC 850 and asctime) recipients are asked to read. Null for anything else.
 */
export function parseHttpDate(value: string): number | null {
  let match = /^[A-Z][a-z]{2}, (\d{2}) ([A-Z][a-z]{2}) (\d{4}) (\d{2}):(\d{2}):(\d{2}) GMT$/.exec(value);
  let day: string, month: string, year: number, time: string[];
  if (match) {
    [day, month] = [match[1], match[2]];
    year = Number(match[3]);
    time = match.slice(4, 7);
  } else if ((match = /^[A-Z][a-z]+, (\d{2})-([A-Z][a-z]{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2}) GMT$/.exec(value))) {
    [day, month] = [match[1], match[2]];
    // A two-digit year more than 50 years ahead is in the past century (RFC 9110 §5.6.7).
    year = 2000 + Number(match[3]);
    if (year > new Date().getUTCFullYear() + 50) year -= 100;
    time = match.slice(4, 7);
  } else if ((match = /^[A-Z][a-z]{2} ([A-Z][a-z]{2}) ([ \d]\d) (\d{2}):(\d{2}):(\d{2}) (\d{4})$/.exec(value))) {
    [month, day] = [match[1], match[2].trim()];
    year = Number(match[6]);
    time = match.slice(3, 6);
  } else {
    return null;
  }
  const index = MONTHS.indexOf(month);
  const [hours, minutes, seconds] = time.map(Number);
  if (index < 0 || hours > 23 || minutes > 59 || seconds > 60) return null;
  const at = Date.UTC(year, index, Number(day), hours, minutes, seconds);
  return new Date(at).getUTCDate() === Number(day) ? at : null;
}

/**
 * Retry-After in whole seconds from now, in either form: delta seconds, or an HTTP date measured
 * against the reply's own Date header (the server's clock), else the device clock. A date already past asks no wait.
 */
function retryAfterSeconds(value: string | null, date: string | null): number | undefined {
  if (!value) return undefined;
  if (/^\d+$/.test(value)) return Number.isSafeInteger(Number(value)) ? Number(value) : undefined;
  const until = parseHttpDate(value);
  if (until === null) return undefined;
  const now = (date === null ? null : parseHttpDate(date)) ?? Date.now();
  const seconds = Math.ceil((until - now) / 1_000);
  return seconds > 0 ? seconds : undefined;
}
