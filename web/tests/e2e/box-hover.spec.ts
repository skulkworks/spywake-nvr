import { randomUUID } from 'node:crypto';
import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info } from '../../src/lib/sw/api';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The box under a mouse that rests on the camera's picture: one move onto it is enough, and it stays drawn
// focused, its label in full, for as long as the mouse is there, whatever the player does meanwhile. A left object is
// the box, since it stands still and is drawn on live and on recorded video alike. Each test moves the mouse once and
// then reads the box over a second and a half, so a label that only flashes past fails. Nothing here saves or opens a
// picture of a camera: the boxes are read through the media worker's probe.

const S = 1_000_000;
const FULL = /^LEFT OBJECT · \d+:\d{2}$/;
type TestWindow = Window & {
  swCameraProbe?: (lane: 'recorded') => Promise<BoxProbe | null>;
  swCameraTimeline?: () => { playback: { kind: string; pictureUs: number | null; recordedShown: boolean } };
};

test.describe('a mouse resting on a box', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let item: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    await fixture.api('PUT', `/zones/${randomUUID()}`, {
      camera_id: id, name: 'Parcel zone', classes: [], left_objects: true,
      polygon: [{ x: 0.1, y: 0.1 }, { x: 0.9, y: 0.1 }, { x: 0.9, y: 0.9 }, { x: 0.1, y: 0.9 }],
    }, { 'If-None-Match': '*' });
    // The zone's empty scene first, then the parcel.
    await new Promise((done) => setTimeout(done, 3_000));
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: at, to_us: at + 2 * S, from: [0.13, 0.30, 0.12, 0.16], to: [0.13, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
      { from_us: at + 2 * S, to_us: at + 300 * S, from: [0.25, 0.30, 0.12, 0.16], to: [0.25, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
    ]);
    await expect.poll(async () => {
      item = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=left_object&order=desc&limit=10`)).value.items[0];
      return item !== undefined;
    }, { timeout: 60_000, message: 'a left object' }).toBe(true);
  });

  test.afterAll(async () => { await fixture?.close(); });

  const playback = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraTimeline!().playback);

  /** The object's box as last drawn on the recorded picture, or null. */
  async function region(page: Page) {
    const probe = await page.evaluate(() => (window as TestWindow).swCameraProbe?.('recorded') ?? null);
    const box = probe?.boxes.find((each) => each.identity === `region:${item.id}`);
    return probe && box ? { probe, box } : null;
  }

  async function open(page: Page) {
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await expect(page.locator(`[data-event-row="${item.id}"]`)).toBeVisible({ timeout: 15_000 });
  }

  /** Plays the event from the keyboard, so the mouse stays where it is. */
  async function play(page: Page) {
    await page.locator(`[data-event-row="${item.id}"]`).focus();
    await page.keyboard.press('Enter');
    await expect.poll(async () => { const { kind, recordedShown } = await playback(page); return `${kind} ${recordedShown}`; }, { timeout: 15_000 }).toBe('playing true');
    await expect.poll(async () => (await region(page)) !== null).toBe(true);
  }

  /** The middle of the box on the page. */
  async function middle(page: Page) {
    const { probe, box } = (await region(page))!;
    const picture = (await page.locator('[data-recorded-canvas]').boundingBox())!;
    const [x, y, w, h] = box.canvas;
    return [picture.x + (x + w / 2) / probe.width * picture.width, picture.y + (y + h / 2) / probe.height * picture.height] as const;
  }

  /** The recorded picture has the box focused, and goes on having it while it plays: every look at it, for 1.5 s. */
  async function staysFocused(page: Page) {
    await expect.poll(async () => (await region(page))?.box.label?.text ?? '', { timeout: 5_000 }).toMatch(FULL);
    const from = (await playback(page)).pictureUs!;
    const seen: string[] = [];
    for (let look = 0; look < 15; look++) {
      await page.waitForTimeout(100);
      seen.push((await region(page))?.box.label?.text ?? 'no label');
    }
    expect(seen.filter((label) => !FULL.test(label)), `the label, over 1.5 s: ${seen.join(', ')}`).toEqual([]);
    await expect(page.locator('.over-box')).toHaveCount(1);
    const now = await playback(page);
    expect(now.kind).toBe('playing');
    expect(now.pictureUs! - from, 'it played meanwhile').toBeGreaterThan(S / 2);
  }

  test('keeps it focused while recorded video plays, and lets go when it leaves', async ({ page }) => {
    await open(page);
    await play(page);
    await page.mouse.move(...await middle(page));
    await staysFocused(page);
    const picture = (await page.locator('[data-recorded-canvas]').boundingBox())!;
    await page.mouse.move(picture.x + 2, picture.y + 2);
    await expect.poll(async () => (await region(page))?.box.label?.text).toBe('LEFT OBJECT');
    await expect(page.locator('.over-box')).toHaveCount(0);
  });

  test('has it focused on the recording that takes over from live under it', async ({ page }) => {
    await open(page);
    await play(page);
    const at = await middle(page);
    await page.keyboard.press('g');
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-timeline', 'live');
    await expect.poll(async () => (await playback(page)).recordedShown).toBe(false);
    await page.mouse.move(...at);
    await page.waitForTimeout(300);
    await play(page);
    await staysFocused(page);
  });
});
