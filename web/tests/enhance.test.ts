// Enhance on the web: when it is offered, what it says (both as in the apps: `shared-fixtures/enhance.json`, which
// their tests read too), and one press from asking the server to the picture or a refusal.
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { snapshotItems } from '../src/ui/camera-save';
import {
  ASK_AGAIN_MS, covers, ENHANCE, ENHANCE_CHIPS, enhancedFileName, Enhancer, insidePicture, LARGEST_PART, mainRecorded, offersEnhance, placeOf, REFUSED_FOR_MS, SETTLED_MS, SIGN_AFTER_MS, sourceSize, usedPart, wordPlace, type EnhanceView, sending } from '../src/ui/enhance';

type Four = [number, number, number, number];
type Shared = {
  words: Record<string, string>; chips: { chip: string; key: string }[]; largestPart: number; signAfterMs: number;
  mainRecorded: { why: string; at: number; read: boolean | null; footage?: { earliest_us: number; recording_since_us?: number; last_end_us?: number } | null; is: boolean }[];
  sizes: { why: string; mainRecorded: boolean; main: [number, number] | null; shown: [number, number]; is: [number, number] }[];
  offered: { why: string; picture: [number, number]; part: Four; drawn: number; recorded?: boolean; still?: boolean; zoomed?: boolean; is: boolean }[];
};
const shared = JSON.parse(readFileSync(new URL('../../shared-fixtures/enhance.json', import.meta.url), 'utf8')) as Shared;
const PART = { x: 0.25, y: 0.5, w: 0.125, h: 0.125 };
const AT = 1_800_000_000_000_000;

describe('the rules both clients share', () => {
  it.each(shared.offered)('$why', ({ picture: [width, height], part: [x, y, w, h], drawn, recorded = true, still = true, zoomed = true, is }) => {
    expect(offersEnhance({ recorded, still, zoomed, picture: { width, height }, part: { x, y, w, h }, drawn })).toBe(is);
  });

  it.each(shared.mainRecorded)('the main stream, $why', ({ at, read, footage, is }) => {
    expect(mainRecorded(at, read, footage)).toBe(is);
  });

  it.each(shared.sizes)('$why', ({ mainRecorded: main, main: mainSize, shown, is }) => {
    const size = ([width, height]: [number, number]) => ({ width, height });
    expect(sourceSize(main, mainSize && size(mainSize), size(shown))).toEqual(size(is));
  });

  it('is not offered before there is a picture or a part', () => {
    const moment = { recorded: true, still: true, zoomed: true, picture: { width: 3840, height: 2160 }, part: PART, drawn: 1600 };
    expect(offersEnhance(moment)).toBe(true);
    expect(offersEnhance({ ...moment, picture: null })).toBe(false);
    expect(offersEnhance({ ...moment, part: null })).toBe(false);
  });

  it('says the same', () => {
    const { fileName, ...words } = shared.words;
    expect(ENHANCE).toEqual(words);
    expect(enhancedFileName('Front Door', AT, 'UTC')).toBe(fileName);
    expect([LARGEST_PART, SIGN_AFTER_MS]).toEqual([shared.largestPart, shared.signAfterMs]);
  });

  it('saves what is shown first, and still offers the original', () => {
    const items = snapshotItems({ still: false, detects: true, boxesOn: false, enhanced: true });
    expect(items.map((item) => item.label)).toEqual([shared.words.save, shared.words.original]);
    // The original names its boxes, which is what tells it from the button's own way.
    expect(items.map((item) => item.boxes)).toEqual([null, false]);
  });
});

describe('where it goes', () => {
  it('reads the part the server used', () => {
    expect(usedPart('0.2500000,0.5000000,0.1250000,0.1250000')).toEqual(PART);
    for (const bad of [null, '', '0.1,0.2,0.3', '0.1,0.2,0.3,', '0,0,0,1', '0.1,0.2,0.3,x', '1,2,3,4,5']) expect(usedPart(bad)).toBeNull();
  });

  it('lies where the picture under it lies, reaching past the edges by the whole pixels', () => {
    expect(placeOf(PART, PART)).toEqual({ left: 0, top: 0, width: 100, height: 100 });
    // The canvas ends on whole screen pixels, which can be past the picture. The server is asked for what is there.
    expect(insidePicture({ x: 0.75, y: -0.001, w: 0.251, h: 0.5 })).toEqual({ x: 0.75, y: 0, w: 0.25, h: 0.499 });
    const place = placeOf({ x: 0.2, y: 0.5, w: 0.3, h: 0.25 }, { x: 0.25, y: 0.5, w: 0.2, h: 0.2 });
    expect(place.left).toBeCloseTo(-25);
    expect(place.width).toBeCloseTo(150);
    expect(place.height).toBeCloseTo(125);
  });

  it('keeps the word inside the saved picture', () => {
    for (const [width, height] of [[3840, 2160], [640, 360], [160, 90], [900, 3000]] as const) {
      const { size, x, y } = wordPlace(width, height);
      expect(x).toBeGreaterThan(0);
      expect(y).toBeGreaterThan(0);
      expect(y + size * 2).toBeLessThanOrEqual(height);
    }
  });
});

describe('one press', () => {
  let views: EnhanceView[], asked: AbortSignal[], answers: (Response | null)[];
  let enhancer: Enhancer;
  const answer = (status: number, headers: Record<string, string>) => new Response(status === 200 ? 'jpeg' : null, { status, headers });
  const made = () => answer(200, { 'X-Enhanced-Part': '0.25,0.5,0.125,0.125', 'X-Picture-Us': String(AT) });
  const settle = () => vi.advanceTimersByTimeAsync(0);
  const close = vi.fn();
  const bitmap = { close } as unknown as ImageBitmap;

  beforeEach(() => {
    vi.useFakeTimers();
    close.mockClear();
    [views, asked, answers] = [[], [], []];
    enhancer = new Enhancer({
      ask: (_part, _at, signal) => async () => { asked.push(signal); return answers.shift() ?? null; },
      after: (ms, run) => { const id = setTimeout(run, ms); return () => clearTimeout(id); },
      changed: (view) => views.push(view),
      decode: async () => bitmap,
    });
  });
  afterEach(() => { vi.useRealTimers(); });

  it('shows the picture, and the original when pressed again, keeping nothing', async () => {
    answers = [made(), made()];
    enhancer.press(PART, AT);
    await settle();
    expect(views.map((view) => view.kind)).toEqual(['working', 'on']);
    expect(enhancer.view).toMatchObject({ kind: 'on', picture: { part: PART, ptsUs: AT, bitmap } });
    enhancer.press(PART, AT);
    expect(enhancer.view.kind).toBe('off');
    expect(close).toHaveBeenCalledOnce();
    enhancer.press(PART, AT);
    await settle();
    expect(asked).toHaveLength(2);
  });

  it('shows that it works only when it takes a while', async () => {
    let give = (_: Response) => {};
    enhancer = new Enhancer({
      ask: () => () => new Promise((done) => { give = done; }),
      after: (ms, run) => { const id = setTimeout(run, ms); return () => clearTimeout(id); },
      changed: (view) => views.push(view),
      decode: async () => bitmap,
    });
    enhancer.press(PART, AT);
    await vi.advanceTimersByTimeAsync(SIGN_AFTER_MS - 1);
    expect(views).toEqual([{ kind: 'working', sign: false, preparing: false }]);
    await vi.advanceTimersByTimeAsync(1);
    expect(views.at(-1)).toEqual({ kind: 'working', sign: true, preparing: false });
    give(made());
    await settle();
    expect(views.at(-1)!.kind).toBe('on');
  });

  it('drops an answer that comes after it was ended', async () => {
    answers = [made()];
    enhancer.press(PART, AT);
    enhancer.end();
    await settle();
    expect(asked[0]!.aborted).toBe(true);
    expect(views.map((view) => view.kind)).toEqual(['working', 'off']);
  });

  it('stays when a panel opens beside it, and is made again where it does not cover the view then', async () => {
    answers = [made(), made()];
    enhancer.press(PART, AT);
    await settle();
    const room = async (part: typeof PART | null) => {
      enhancer.resized(() => part && { part, atUs: AT });
      expect(enhancer.settling).toBe(true);
      await vi.advanceTimersByTimeAsync(SETTLED_MS);
      expect(enhancer.settling).toBe(false);
    };
    await room({ ...PART, h: PART.h / 2 });
    expect([asked.length, enhancer.view.kind]).toEqual([1, 'on']);
    const shown = views.length;
    await room({ ...PART, x: PART.x - 0.05, w: PART.w + 0.1 });
    // Never without one in between.
    expect([asked.length, views.slice(shown).map((view) => view.kind)]).toEqual([2, ['on']]);
    await room(null);
    expect(enhancer.view.kind).toBe('off');
    expect(covers(PART, { ...PART, y: PART.y - 0.01 })).toBe(false);
  });

  // The enhanced picture can be compared with the original.
  it('switches to the original and back without asking again, and starts with the enhanced one', async () => {
    expect(ENHANCE_CHIPS).toEqual(shared.chips);
    const original = () => enhancer.view.kind === 'on' && enhancer.view.original;
    answers = [made(), made(), made()];
    enhancer.compare();
    expect(enhancer.view.kind).toBe('off');
    enhancer.press(PART, AT);
    await settle();
    const first = enhancer.view.kind === 'on' ? enhancer.view.picture : null;
    expect([first !== null, original()]).toEqual([true, false]);
    enhancer.compare();
    expect(enhancer.view).toEqual({ kind: 'on', picture: first, original: true });
    expect(asked).toHaveLength(1);
    expect(close).not.toHaveBeenCalled();
    // One for a room of another size leaves the original on the screen.
    enhancer.resized(() => ({ part: { ...PART, x: PART.x - 0.05, w: PART.w + 0.1 }, atUs: AT }));
    await vi.advanceTimersByTimeAsync(SETTLED_MS);
    expect([asked.length, original()]).toEqual([2, true]);
    enhancer.compare();
    expect(original()).toBe(false);
    enhancer.compare();
    enhancer.end();
    enhancer.press(PART, AT);
    await settle();
    expect([enhancer.view.kind, original()]).toEqual(['on', false]);
  });

  it('goes on by itself while the server gets its model', async () => {
    const preparing = () => answer(409, { 'X-Error-Code': 'enhance_preparing' });
    answers = [preparing(), preparing(), made()];
    enhancer.press(PART, AT);
    await settle();
    expect(enhancer.view).toEqual({ kind: 'working', sign: true, preparing: true });
    await vi.advanceTimersByTimeAsync(ASK_AGAIN_MS * 2);
    expect(enhancer.view.kind).toBe('on');
    expect(asked).toHaveLength(3);
  });

  /** The first press of all sent a picture of a few MB every two seconds while the server got its model. */
  it('sends the part once the server has its model, and cuts it out once', async () => {
    const preparing = () => answer(409, { 'X-Error-Code': 'enhance_preparing' });
    const answers = [preparing(), preparing(), answer(204, {}), answer(429, { 'X-Error-Code': 'rate_limited' }), made()];
    const sent: number[] = [], cut = vi.fn(async () => ({ blob: new Blob(['a picture']) }));
    const ask = sending(cut(), async (_part, body) => { sent.push(body.size); return answers.shift()!; });
    const codes = [];
    for (let i = 0; i < 4; i++) codes.push((await ask())!.status);
    expect(codes).toEqual([409, 409, 429, 200]);
    expect(sent).toEqual([0, 0, 0, 9, 9]);
    expect(cut).toHaveBeenCalledTimes(1);
    expect(await sending(Promise.resolve(null), async () => made())()).toBeNull();
  });

  it('waits its turn, as long as the server says', async () => {
    answers = [answer(429, { 'X-Error-Code': 'rate_limited', 'Retry-After': '2' }), made()];
    enhancer.press(PART, AT);
    await vi.advanceTimersByTimeAsync(1_900);
    expect(asked).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);
    expect(enhancer.view.kind).toBe('on');
  });

  it.each([
    ['enhance_no_model', ENHANCE.serverOffline], ['footage_gone', ENHANCE.gone], ['unavailable', ENHANCE.failed], [null, ENHANCE.failed],
  ])('says why not in a sentence, for a few seconds: %s', async (code, text) => {
    answers = [code === null ? null : answer(409, { 'X-Error-Code': code })];
    enhancer.press(PART, AT);
    await settle();
    expect(enhancer.view).toEqual({ kind: 'refused', text });
    await vi.advanceTimersByTimeAsync(REFUSED_FOR_MS);
    expect(enhancer.view.kind).toBe('off');
  });
});
