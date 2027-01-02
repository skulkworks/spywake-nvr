// A clip sent with a link: what can be sent, what is said of a link, what is asked and when, and the sheet as it opens.
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import type { ClipLink, User } from '../src/lib/sw/api';
import { Control } from '../src/lib/sw/control';
import {
  clipChoices, copyNote, CLIP_LINKS_CAPABILITY, CLIP_LINKS_LIST_CAPABILITY, DAYS, endLabel, firstChoice, LinkList, linkLine, linkTitle, linkWords, readAgainMs, readyWords, refusedWords, sendsLinks, sentText, shareLink, stillChoice,
  type ClipSource,
} from '../src/ui/clip-links';
import { rowEntries } from '../src/ui/event-row-menu';
import { spanText } from '../src/ui/camera-save';
import { putUserBody, sendLinksChange, userFields } from '../src/ui/settings/people';
import { searchSettings, visibleSections } from '../src/ui/settings/sections';
import Harness from './harness/SendLinkHarness.svelte';

const S = 1_000_000, DAY = 86_400 * S;
/** Fri 1 January 2027, 14:07:30. */
const NOW = Date.UTC(2027, 0, 1, 14, 7, 30) * 1_000;
const limits = { export_max_duration_us: 600 * S, export_max_bytes: 1e9, export_max_gaps: 100, playback_max_duration_us: 3_600 * S };
const ability = { skipGaps: true, limits };
const link: ClipLink = {
  id: 'a', camera_id: 'cam', camera_name: 'Driveway', start_us: NOW - 150 * S, end_us: NOW - 30 * S, made_at_us: NOW, days: 7, stops_at_us: NOW + 7 * DAY - 150 * S,
  made_by: 'Anna', mine: true, state: 'ready', sent_bytes: 34_400_000, total_bytes: 60_124_432, link: 'https://share.test/x#secret', original_ready: true, plays_everywhere: true, opened: 0,
};
const source = (event: ClipSource['event'], from = NOW - 9_000 * S): ClipSource => ({
  cameraId: 'cam', cameraName: 'Driveway', atUs: NOW - 60 * S, event, oldest: { mainUs: from, mainAbsent: false },
});

type Shared = {
  now_us: number; words: Record<string, string>; days: { days: number; label: string }[];
  offered: { capabilities: string[]; may: boolean | null; sends: boolean }[];
  choices: { cases: { at: number; event: [number, number | null] | null; oldest: number; skipGaps: boolean; longest?: number; first: string; choices: { label: string; range?: number[]; off?: string }[] }[] };
  spans: { range: number[]; says: string }[]; titles: { start: number; end: number; says: string }[]; sent: { sent: number; total: number; says: string }[];
  ready: { stops: number | null; says: string }[];
  links: { usual: SharedLink; cases: { link: SharedLink; says: string; line?: [string, string]; button: string; again: number }[] };
  refused: { cases: { status: number; code: string; message?: string; change?: number; says: string; offer?: number[] }[]; unreachable: string; notEnded: string };
};
type SharedLink = { stops?: number; last_opened?: number; problem?: [string, string] } & Partial<Omit<ClipLink, 'problem'>>;

const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/clip-links.json', import.meta.url), 'utf8')) as Shared;

describe('what the apps say too, from shared-fixtures/clip-links.json', () => {
  const now = shared.now_us, at = (seconds: number) => now + seconds * S;
  const range = ([start, end]: number[]) => ({ start_us: at(start), end_us: at(end) });

  it('has the same words, lengths and days', () => {
    const files = ['SendLinkSheet.svelte', 'ClipLinkRows.svelte', 'clip-links.ts'].map((file) => readFileSync(new URL(`../src/ui/${file}`, import.meta.url), 'utf8')).join('');
    for (const words of [...Object.values(shared.words), shared.refused.unreachable, shared.refused.notEnded]) expect(files).toContain(words);
    expect(DAYS.map(({ value, label }) => ({ days: Number(value), label }))).toEqual(shared.days);
    for (const { capabilities, may, sends } of shared.offered) expect(sendsLinks({ info: { capabilities }, session: { may_send_links: may ?? undefined } })).toBe(sends);
    for (const each of shared.choices.cases) {
      const choices = clipChoices({
        cameraId: 'cam', cameraName: 'Driveway', atUs: at(each.at), oldest: { mainUs: at(each.oldest), mainAbsent: false },
        event: each.event && { startUs: at(each.event[0]), endUs: each.event[1] === null ? null : at(each.event[1]) },
      }, now, { skipGaps: each.skipGaps, limits: { ...limits, export_max_duration_us: (each.longest ?? 600) * S } });
      expect(choices.map(({ label, range: cut, off }) => ({ label, range: cut, off }))).toEqual(each.choices.map(({ label, range: cut, off }) => ({ label, range: cut ? range(cut) : null, off: off ?? null })));
      expect(choices.find((choice) => choice.value === firstChoice(choices))?.label).toBe(each.first);
    }
  });

  it('says the same of a link and of a refusal', () => {
    for (const each of shared.spans) expect(`Driveway, ${spanText(range(each.range), now, 'UTC')}`).toBe(each.says);
    for (const each of shared.titles) expect(linkTitle({ ...link, ...range([each.start, each.end]) }, now, 'UTC')).toBe(each.says);
    for (const each of shared.sent) expect(sentText(each.sent, each.total)).toBe(each.says);
    for (const each of shared.ready) expect(readyWords({ stops_at_us: each.stops === null ? undefined : at(each.stops) }, now, 'UTC')).toBe(each.says);
    for (const each of shared.links.cases) {
      const { stops, last_opened, problem, ...rest } = { ...shared.links.usual, ...each.link };
      const one: ClipLink = { ...link, ...rest, stops_at_us: at(stops!), last_opened_at_us: last_opened === undefined ? undefined : at(last_opened), problem: problem && { code: problem[0], message: problem[1] } };
      const line = linkLine(one);
      expect([linkWords(one, now, 'UTC'), line && [line.tone, line.text], endLabel(one), readAgainMs([one])]).toEqual([each.says, each.line ?? null, each.button, each.again * 1_000]);
    }
    for (const each of shared.refused.cases) {
      const error = { code: each.code, message: each.message ?? 'x' };
      const result = { ok: false, kind: 'api', code: each.code, error, status: each.status, changeUs: each.change === undefined ? undefined : at(each.change) } as Parameters<typeof refusedWords>[0];
      expect(refusedWords(result, 'Driveway', range([-100, 0]))).toEqual({ text: each.says, offer: each.offer ? range(each.offer) : null });
    }
  });
});

describe('who may, and what', () => {
  it('is offered only with the capability and the right', () => {
    const can = (capabilities: string[], may?: boolean) => sendsLinks({ info: { capabilities }, session: { may_send_links: may } });
    expect([can([CLIP_LINKS_CAPABILITY], true), can([CLIP_LINKS_CAPABILITY]), can([CLIP_LINKS_LIST_CAPABILITY], true), sendsLinks(null)]).toEqual([true, false, false, false]);
    expect(rowEntries({ saves: true, shares: true, sends: true }).map((entry) => entry.label)).toEqual(['Open', 'Save event', 'Send a link…', 'Share']);
  });

  it('is the event first, with 3 s either side, or a length around the time shown, and never more than 10 minutes', () => {
    const choices = clipChoices(source({ startUs: NOW - 100 * S, endUs: NOW - 60 * S }), NOW, ability);
    expect(choices.map((each) => each.label)).toEqual(['The event', '30 s', '2 min', '10 min']);
    expect(choices[0].range).toEqual({ start_us: NOW - 103 * S, end_us: NOW - 57 * S });
    expect(firstChoice(choices)).toBe('event');
    const long = clipChoices(source({ startUs: NOW - 2_000 * S, endUs: NOW - 60 * S }), NOW, ability);
    expect(long[0]).toMatchObject({ range: null, off: 'Longer than the 10 minutes a link can hold' });
    expect(firstChoice(long)).toBe('30 s');
    expect(clipChoices(source(null, NOW + S), NOW, ability).every((each) => each.off !== null)).toBe(true);
    // The server takes less than it did while the sheet is open: what was chosen can't be sent any more.
    const shorter = clipChoices(source({ startUs: NOW - 100 * S, endUs: NOW - 60 * S }), NOW, { skipGaps: false, limits: { ...limits, export_max_duration_us: 60 * S } });
    expect([stillChoice(choices, '10 min').value, stillChoice(shorter, '10 min').value]).toEqual(['10 min', 'event']);
  });

  it('is a right of a person, kept with the others', () => {
    const user = { name: 'Kim', role: 'viewer', grants: [] } as unknown as User;
    const on = sendLinksChange(true).apply(user);
    expect([userFields(user, 'may_send_links'), userFields(on, 'may_send_links')]).toEqual([false, true]);
    expect(putUserBody(on).may_send_links).toBe(true);
    expect('may_send_links' in putUserBody(user)).toBe(false);
  });

  it('has a page for administrators, which stays while links are out', () => {
    const ids = (capabilities: string[], role: 'admin' | 'viewer' = 'admin') => visibleSections(role, capabilities).map((section) => section.id);
    expect([ids([]).includes('links'), ids([CLIP_LINKS_LIST_CAPABILITY]).includes('links'), ids([CLIP_LINKS_LIST_CAPABILITY], 'viewer').includes('links')]).toEqual([false, true, false]);
    expect(searchSettings('revoke link', visibleSections('admin', [CLIP_LINKS_LIST_CAPABILITY]), [CLIP_LINKS_LIST_CAPABILITY])[0]?.section.id).toBe('links');
  });
});

describe('what is said of a link', () => {
  const words = (change: Partial<ClipLink>, who = false) => linkWords({ ...link, ...change }, NOW, 'UTC', who);
  it('names the clip, when it stops and how often it was opened', () => {
    expect(linkTitle(link, NOW, 'UTC')).toBe('Driveway, Today 14:05, 2 min');
    expect(linkTitle({ ...link, end_us: link.start_us + 65 * S }, NOW + 3 * DAY, 'UTC')).toBe('Driveway, Fri 1 Jan 14:05, 1 min 5 s');
    expect(readyWords(link, NOW, 'UTC')).toBe('Your link is ready. It stops on Fri 8 Jan at 14:05.');
    expect(words({})).toBe('Stops in 7 days. Not opened yet.');
    expect(words({ stops_at_us: NOW + 24 * 3_600 * S, opened: 1, last_opened_at_us: NOW - 60 * S })).toBe('Stops in 24 hours. Opened once, today at 14:06.');
    expect(words({ stops_at_us: NOW + 60 * S, opened: 3, last_opened_at_us: NOW - 2 * DAY, plays_everywhere: false }))
      .toBe('Stops in 1 minute. Opened 3 times, last on Wed 30 Dec at 14:07. May not play in every browser.');
    expect([words({}, true), words({ mine: false }, true), words({ mine: false, made_by: undefined }, true)].map((text) => text.split('. ')[0]))
      .toEqual(['Made by you', 'Made by Anna', 'Made by somebody who was removed']);
  });
  it('says how far it is, and what is wrong', () => {
    expect([words({ state: 'preparing' }), words({ state: 'uploading' })]).toEqual(['Preparing the video…', 'Uploading, 34 of 60 MB']);
    expect([sentText(300_000, 4_200_000), sentText(4e8, 1.2e9)]).toEqual(['0.3 of 4.2 MB', '0.4 of 1.2 GB']);
    const problem = { code: 'unreachable', message: 'Our service can’t be reached.' };
    expect([copyNote(link), copyNote({ state: 'uploading' }), copyNote({ state: 'ready' })]).toEqual([null, null, shared.words.noCopy]);
    expect([linkLine({ state: 'uploading', problem })?.tone, linkLine({ state: 'failed', problem })?.tone, linkLine({ state: 'ready' })]).toEqual(['slow', 'bad', null]);
  });
  it('offers the part before a change of format, and says a limit as the server does', async () => {
    const range = { start_us: NOW - 100 * S, end_us: NOW };
    const answer = async (status: number, body: object, headers = {}) => {
      const client = new Control('https://nvr.test', vi.fn(async () => new Response(JSON.stringify(body), { status, headers })) as unknown as typeof fetch);
      const result = await client.sendClip({ camera_id: 'cam', ...range, days: 7 }, 'key');
      if (result.ok) throw new Error('It was taken.');
      return refusedWords(result, 'Driveway', range);
    };
    expect((await answer(409, { code: 'format_change', message: 'x' }, { 'X-Format-Change-Us': String(NOW - 40 * S) })).offer).toEqual({ start_us: NOW - 100 * S, end_us: NOW - 40 * S });
    expect(await answer(409, { code: 'share_limit', message: 'There are 50 links already.', reason: 'clips' })).toEqual({ text: 'There are 50 links already.', offer: null });
  });
});

describe('the list', () => {
  afterEach(() => { vi.useRealTimers(); });
  it('is read each second while a clip is on its way, and a read that was under way puts nothing old back', async () => {
    expect([null, [link], [{ ...link, state: 'uploading' as const }], [{ ...link, original_ready: false }]].map(readAgainMs)).toEqual([5_000, 15_000, 1_000, 5_000]);
    vi.useFakeTimers();
    const answers: ((links: ClipLink[]) => void)[] = [];
    const clipLinks = vi.fn(() => new Promise((done) => { answers.push((links) => done({ ok: true, value: { links } })); }));
    const list = new LinkList({ clipLinks } as unknown as Control);
    let seen: readonly ClipLink[] | null = null;
    list.links.subscribe((links) => { seen = links; });
    const away = list.look();
    list.add({ ...link, state: 'preparing' });
    answers[0]([]);
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toHaveLength(1);
    answers[1]([{ ...link, state: 'uploading' }]);
    await vi.advanceTimersByTimeAsync(1_000);
    expect([clipLinks.mock.calls.length, seen![0].state]).toEqual([3, 'uploading']);
    away();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(clipLinks).toHaveBeenCalledTimes(3);
  });
  it('is not asked for again once the server refused it', async () => {
    vi.useFakeTimers();
    for (const status of [401, 403]) {
      const clipLinks = vi.fn(async () => ({ ok: false, kind: 'api', status, code: 'x', error: { code: 'x', message: 'x' } })), refused = vi.fn();
      const away = new LinkList({ clipLinks } as unknown as Control, refused).look();
      await vi.advanceTimersByTimeAsync(60_000);
      expect([clipLinks.mock.calls.length, refused.mock.calls.length]).toEqual([1, 1]);
      away();
    }
  });
  it('shares the link alone, and a sheet that was closed is no failure', async () => {
    const share = vi.fn(async () => {});
    expect([await shareLink('https://share.test/x#k', { share }), share.mock.calls]).toEqual([true, [[{ url: 'https://share.test/x#k' }]]]);
    expect(await shareLink('x', { share: async () => { throw new DOMException('', 'AbortError'); } })).toBe(true);
    expect(await shareLink('x', { share: async () => { throw new DOMException('', 'NotAllowedError'); } })).toBe(false);
  });
});

describe('what is on the page', () => {
  const page = (props: object) => render(Harness, { props: { nowUs: NOW, limits, ...props } }).body.replace(/<!--.*?-->/g, '');
  it('the sheet opens on the event and 7 days, says what goes and who can watch, and Make Link is ready', () => {
    const body = page({ source: source({ startUs: NOW - 100 * S, endUs: NOW - 60 * S }) });
    expect([...body.matchAll(/value="([^"]+)"[^>]* checked/g)].map((match) => match[1])).toEqual(['event', '7']);
    expect(body).toContain('Driveway, 14:05:47–14:06:33');
    expect(body).toContain('Anyone with the link can watch this clip until then. It is locked on your server first, so we can’t watch it.');
    expect(body.match(/<button[^>]*data-make-link[^>]*>/)![0]).not.toMatch(/disabled/);
  });
  it('never writes the link itself on the page', () => {
    const body = page({ links: [link, { ...link, id: 'b', state: 'uploading', link: undefined }] });
    expect(body).not.toContain('secret');
    expect([...body.matchAll(/<button[^>]*>([^<]+)</g)].map((match) => match[1])).toEqual(['Copy Link', 'End Link…', 'Stop']);
  });
});
