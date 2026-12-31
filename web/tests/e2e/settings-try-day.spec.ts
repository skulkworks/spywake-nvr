import { randomUUID } from 'node:crypto';
import { expect, test, type Cookie } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, NewTrial, Trial } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A picture of a day tried (settings TryDay) opens its event's video over the zone editor, and closing it goes back to
// the outline that isn't saved. The camera is synthetic and its event is from now, so the answer about yesterday is
// made up here; the event and its video are the server's own.

const S = 1_000_000;
type TestWindow = Window & { swCameraTimeline?: () => { playback: { kind: string; recordedShown: boolean } } };

test('an event of the day tried plays over the zone editor, which keeps its outline', async ({ page }) => {
  test.setTimeout(120_000);
  const fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
  try {
    const admin: Cookie = await fixture.sessionCookie();
    const id = fixture.cameras[0].id;
    const zone = randomUUID();
    const polygon = [{ x: 0.1, y: 0.1 }, { x: 0.6, y: 0.1 }, { x: 0.6, y: 0.9 }, { x: 0.1, y: 0.9 }];
    await fixture.api('PUT', `/zones/${zone}`, { camera_id: id, name: 'Yard', classes: [], polygon }, { 'If-None-Match': '*' });
    const info = (await fixture.api<Info>('GET', '/info')).value;
    expect(info.capabilities).toContain('analysis.trials.v1');
    await fixture.scriptAnalysis([{ from_us: info.now_us + S, to_us: info.now_us + 7 * S, from: [0.1, 0.4, 0.1, 0.25], to: [0.7, 0.4, 0.1, 0.25] }]);
    let item: IncidentItem | undefined;
    await expect.poll(async () => {
      item = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&limit=1`)).value.items[0];
      return item?.end_us ?? null;
    }, { timeout: 60_000 }).not.toBeNull();

    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    const asked: NewTrial[] = [];
    await page.route('**/v0/trials**', async (route) => {
      if (route.request().method() === 'GET') {
        await route.fulfill({ json: { items: [{ verdict: 'stays', at_us: item!.activity_start_us, camera_id: id, classes: item!.classes, incident: item }], next: null } });
        return;
      }
      const body = route.request().postDataJSON() as NewTrial;
      asked.push(body);
      const start = (info.now_us - 36 * 3600 * S) as Trial['start_us'];
      await route.fulfill({ json: { id: randomUUID(), day: body.day, start_us: start, end_us: start + 24 * 3600 * S, oldest_day: body.day, camera_ids: [id], counted: 'events',
        before: 1, after: 1, stays: 1, goes: 0, new: 0, unsure: 0, also: null, rules: [], dots: [{ x: 0.4, y: 0.6, held: true }], unknown: [], changed: null, uncovered: false } });
    });
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto(`${fixture.origin}/settings/cameras/${id}`);
    await page.getByRole('button', { name: /Yard/ }).first().click();
    await page.locator('[data-area-try]').click();
    await expect(page.locator('[data-try-answer]')).toHaveText('Nothing changes: the same 1 event in this zone.');
    await expect(page.locator('[data-dot="held"]')).toHaveCount(1);

    // Moved with a key: asked again, with the outline as it is now.
    await page.locator('[data-point="1"]').focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => asked.at(-1)?.change.zone?.value.polygon[1].x).toBeCloseTo(0.61, 5);
    await expect(page.locator('[data-saved-outline]')).toHaveCount(1);
    const outline = page.locator('[data-outline-canvas]');
    const moved = await outline.getAttribute('data-points');

    await page.locator('[data-try-shot]').click();
    await expect(page.locator('[data-try-event="video"]')).toBeVisible();
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraTimeline?.().playback.recordedShown ?? false), { timeout: 20_000 }).toBe(true);
    if (process.env.SW_TRY_SHOTS) await page.screenshot({ path: `${process.env.SW_TRY_SHOTS}/event-video.png` });
    await page.locator('[data-try-event-close]').click();
    await expect(page.locator('[data-try-event]')).toHaveCount(0);
    expect(await outline.getAttribute('data-points')).toBe(moved);
  } finally {
    await fixture.close();
  }
});
