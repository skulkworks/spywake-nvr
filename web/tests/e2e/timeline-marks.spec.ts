import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type CDPSession, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';
import {
  buildTrackItems,
  hitTestTrackLayout,
  isPlainMotion,
  type ClusterPill,
  type EventMark,
  type TimelineEvent,
} from '../../src/ui/timeline/events';
import type { PointerKind } from '../../src/ui/timeline/sizes';
import type { TimelineView } from '../../src/ui/timeline/view';
import {
  DEFAULT_LAB_SETTINGS,
  formatCardLabExtras,
  formatLabHashWith,
  labCase,
  type CardLabExtras,
  type LabSettings,
} from '../../src/ui/timeline/lab/cases';

// Event marks, cluster pills, plain motion ticks, active pulse, selected bracket, hit testing and preview card
// slots, on the lab page at /#timeline-lab served by the fixture server under the real content policy.
// Invented drawn data only; no camera video is ever opened.

let fixture: RecorderFixture;
const problems: string[] = [];

test.beforeAll(async () => {
  fixture = await RecorderFixture.start(0);
});

test.afterAll(async () => {
  await fixture?.close();
});

test.beforeEach(async ({ context, page }) => {
  await useLoopbackApp(context, fixture.origin);
  problems.length = 0;
  page.on('console', (msg) => {
    if (msg.type() === 'error') problems.push(`console: ${msg.text()}`);
  });
  page.on('pageerror', (err) => problems.push(`page: ${err.message}`));
  page.on('request', (req) => {
    const url = new URL(req.url());
    if (url.pathname !== '/' && !url.pathname.startsWith('/assets/')) problems.push(`request: ${url.pathname}`);
  });
  await page.addInitScript(() => {
    document.addEventListener('securitypolicyviolation', (event) => {
      console.error(`CSP violation: ${event.violatedDirective} ${event.blockedURI}`);
    });
  });
});

test.afterEach(async ({ page }) => {
  const policy = await page.evaluate(() => ({
    styleElements: document.querySelectorAll('style').length,
    inlineStyles: [...document.querySelectorAll('[style]')].map((e) => e.outerHTML.slice(0, 80)),
    badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
  }));
  expect(policy).toEqual({ styleElements: 0, inlineStyles: [], badImages: 0 });
  expect(problems).toEqual([]);
});

type RGBA = [number, number, number, number];

type LabWindow = Window & {
  swTrackLab?: {
    draws: number;
    scenes: number;
    itemBuilds: number;
    sceneMs: number[];
    repaintMs: number[];
    pulseMs: number[];
    redraw(count: number): number[];
    width: number;
    view: TimelineView;
    live: boolean;
    busy: boolean;
    commits: number;
    lives: number;
    picks: Array<{ event: TimelineEvent; at: number }>;
    clusters: Array<{ cluster: ClusterPill; view: TimelineView; at: number }>;
    nowUs: number;
    nowChanges: number;
  };
};

const EVENT_CASES = [
  'events-quiet',
  'events-clusters',
  'events-active',
  'events-two-classes',
  'events-motion-on',
  'events-motion-off',
  'events-midnight',
  'events-selected',
  'events-overlap',
] as const;

const PARTS = ['picture', 'row1', 'label', 'time', 'row2'] as const;

const LAYOUT = {
  normal: { size: '184×150', inner: '6,6,172,97 | 6,108,172,18 | 20,109,94,16 | 120,109,58,16 | 6,128,172,16' },
  compact: { size: '156×134', inner: '6,6,144,81 | 6,92,144,18 | 6,93,102,16 | 114,93,36,16 | 6,112,144,16' },
};

async function openLab(
  page: Page,
  settings: Partial<LabSettings> = {},
  card: Partial<CardLabExtras> = {},
  viewport = { width: 1440, height: 900 },
) {
  await page.setViewportSize(viewport);
  const s = { ...DEFAULT_LAB_SETTINGS, ...settings };
  await page.goto('about:blank');
  await page.goto(
    fixture.origin +
      '/' +
      formatLabHashWith(s, { gestures: true, tall: false, wide: false }) +
      formatCardLabExtras({ compact: false, gallery: false, ...card }),
  );
  await page.waitForFunction(() => {
    const lab = (window as LabWindow).swTrackLab;
    return !!lab && lab.draws > 0 && lab.width > 0;
  });
}

async function trackGeo(page: Page) {
  return page.evaluate(() => {
    const root = document.querySelector('.sw-track') as HTMLElement;
    const rect = root.getBoundingClientRect();
    const style = getComputedStyle(root);
    const lab = (window as LabWindow).swTrackLab!;
    return {
      left: rect.left,
      top: rect.top,
      width: lab.width,
      height: rect.height,
      y: rect.top + rect.height / 2,
      dpr: window.devicePixelRatio || 1,
      head: parseFloat(style.getPropertyValue('--sw-track-head')),
      well: parseFloat(style.getPropertyValue('--sw-track-well')),
      view: lab.view,
      nowUs: lab.nowUs,
    };
  });
}

function visibleEventsOf(caseId: string): readonly TimelineEvent[] {
  const c = labCase(caseId);
  const raw = c.events ?? [];
  return c.plainMotion === 'hidden' ? raw.filter((e) => !isPlainMotion(e)) : raw;
}

async function pixelAt(page: Page, xCss: number, yCss: number): Promise<RGBA> {
  return page.evaluate(
    ({ xCss, yCss }) => {
      const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
      const dpr = canvas.width / (canvas.getBoundingClientRect().width || 1);
      const ctx = canvas.getContext('2d')!;
      const x = Math.max(0, Math.min(canvas.width - 1, Math.floor(xCss * dpr)));
      const y = Math.max(0, Math.min(canvas.height - 1, Math.floor(yCss * dpr)));
      const d = ctx.getImageData(x, y, 1, 1).data;
      return [d[0], d[1], d[2], d[3]] as RGBA;
    },
    { xCss, yCss },
  );
}

function parseHex(hex: string): [number, number, number] {
  const m = /^#([0-9a-f]{6})$/i.exec(hex.trim())!;
  return [parseInt(m[1].slice(0, 2), 16), parseInt(m[1].slice(2, 4), 16), parseInt(m[1].slice(4, 6), 16)];
}

function expectRgbNear(got: RGBA, hex: string, label: string, tol = 10): void {
  const want = parseHex(hex);
  for (let i = 0; i < 3; i++) {
    expect(Math.abs(got[i] - want[i]), `${label} channel ${i}: got [${got.join(',')}], want ${hex}`).toBeLessThanOrEqual(tol);
  }
}

async function tapTrack(page: Page, browserName: string, pointer: PointerKind, clientX: number, clientY: number): Promise<void> {
  if (pointer === 'mouse') {
    await page.mouse.click(clientX, clientY);
    return;
  }
  if (browserName === 'chromium') {
    const cdp: CDPSession = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ id: 1, x: Math.round(clientX), y: Math.round(clientY) }],
    });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await cdp.detach();
    return;
  }
  await page.evaluate(
    ({ x, y }) => {
      const target = document.querySelector('.sw-gestures')!;
      target.dispatchEvent(
        new PointerEvent('pointerdown', {
          bubbles: true,
          cancelable: true,
          pointerId: 1,
          pointerType: 'touch',
          isPrimary: true,
          button: 0,
          buttons: 1,
          clientX: x,
          clientY: y,
        }),
      );
      target.dispatchEvent(
        new PointerEvent('pointerup', {
          bubbles: true,
          cancelable: true,
          pointerId: 1,
          pointerType: 'touch',
          isPrimary: true,
          button: 0,
          buttons: 0,
          clientX: x,
          clientY: y,
        }),
      );
    },
    { x: clientX, y: clientY },
  );
}

test.describe('marks, stripes, cluster pills, motion ticks and selected bracket pixels', () => {
  test('draws marks, two-class bottom stripes, cluster pills, motion ticks on/off and the selected bracket', async ({ page }) => {
    // 1. Two-class stripes in PRIMARY_CLASS_ORDER (person orange primary, vehicle blue bottom stripe)
    await openLab(page, { caseId: 'events-two-classes' });
    const g2 = await trackGeo(page);
    const l2 = buildTrackItems(visibleEventsOf('events-two-classes'), g2.view, 'mouse', g2.nowUs);
    const pv = l2.items[0] as EventMark;
    const midX = (pv.x1 + pv.x2) / 2;
    expectRgbNear(await pixelAt(page, midX, g2.head + 15), '#FF7400', 'two-class primary person');
    expectRgbNear(await pixelAt(page, midX, g2.head + 25), '#4F86C6', 'two-class secondary vehicle stripe');

    // 2. Selected bracket in the 16 px head (orange accent)
    await openLab(page, { caseId: 'events-selected' });
    const gs = await trackGeo(page);
    const ls = buildTrackItems(visibleEventsOf('events-selected'), gs.view, 'mouse', gs.nowUs);
    const sel = ls.items.find((it) => it.type === 'event' && it.event.id === 'sel-main') as EventMark;
    // Top bar of bracket sits at head - 7 (y ≈ 9..11), clearly orange
    const bracketX = sel.x1 + 6;
    expectRgbNear(await pixelAt(page, bracketX, gs.head - 6), '#FF7400', 'selected orange bracket in head');

    // 3. Plain motion on vs off at the same tick position
    await openLab(page, { caseId: 'events-motion-on' });
    const gmOn = await trackGeo(page);
    const lmOn = buildTrackItems(visibleEventsOf('events-motion-on'), gmOn.view, 'mouse', gmOn.nowUs);
    const tick = lmOn.motionTicks[0];
    const tickX = (tick.x1 + tick.x2) / 2;
    const tickY = gmOn.head + gmOn.well - 6;
    const onPixel = await pixelAt(page, tickX, tickY);

    await openLab(page, { caseId: 'events-motion-off' });
    const offPixel = await pixelAt(page, tickX, tickY);
    // Motion tick brightens the well pixel noticeably compared to plain motion off
    expect(onPixel[0] - offPixel[0], `motion on ${onPixel} vs off ${offPixel}`).toBeGreaterThan(20);
  });
});

test.describe('active event pulse and prefers-reduced-motion', () => {
  test('pulses the active right edge cheaply with 0 scene builds, and stops under prefers-reduced-motion', async ({ page }) => {
    await openLab(page, { caseId: 'events-active' });
    const before = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { scenes: l.scenes, pulses: l.pulseMs.length };
    });

    await expect
      .poll(async () => page.evaluate(() => (window as LabWindow).swTrackLab!.pulseMs.length), { timeout: 2_000 })
      .toBeGreaterThan(before.pulses + 4);

    const after = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { scenes: l.scenes, pulses: l.pulseMs.length };
    });
    expect(after.scenes - before.scenes, 'pulse frames must never rebuild the scene').toBe(0);

    // Enable prefers-reduced-motion: pulse stops animating completely (0 further pulse frames)
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.waitForTimeout(120);
    const rmBefore = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { draws: l.draws, pulses: l.pulseMs.length };
    });
    await page.waitForTimeout(350);
    const rmAfter = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { draws: l.draws, pulses: l.pulseMs.length };
    });
    expect(rmAfter.pulses - rmBefore.pulses, 'no pulse repaints under reduced motion').toBe(0);
    expect(rmAfter.draws - rmBefore.draws, 'no draws under reduced motion').toBe(0);
    await page.emulateMedia({ reducedMotion: 'no-preference' });
  });

  test('canvas after pulse-strip repaints equals a fresh full paint and does not double the hover hairline', async ({ page }) => {
    await openLab(page, { caseId: 'events-active' });
    const ga = await trackGeo(page);
    // Hover over recorded footage away from any mark so the hover hairline is visible across the well
    const hoverCssX = 120;
    await page.mouse.move(ga.left + hoverCssX, ga.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up')).toBe('true');

    const startPulses = await page.evaluate(() => (window as LabWindow).swTrackLab!.pulseMs.length);
    await expect
      .poll(async () => page.evaluate(() => (window as LabWindow).swTrackLab!.pulseMs.length), { timeout: 2_000 })
      .toBeGreaterThanOrEqual(startPulses + 8);

    const diff = await page.evaluate(async () => {
      const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
      const ctx = canvas.getContext('2d')!;
      const l = (window as LabWindow).swTrackLab!;
      const origNow = performance.now.bind(performance);
      // Freeze clock at an alpha distinct from the previous tick so one pulse-strip repaint definitely runs at t0.
      const t0 = (Math.asin(9 / 11) / (2 * Math.PI)) * 1400;
      const pulsesBefore = l.pulseMs.length;
      Object.defineProperty(performance, 'now', { configurable: true, value: () => t0 });
      try {
        for (let i = 0; i < 4; i++) await new Promise((r) => requestAnimationFrame(r));
        const afterStrip = ctx.getImageData(0, 0, canvas.width, canvas.height).data.slice();
        l.redraw(1);
        const afterRedraw = ctx.getImageData(0, 0, canvas.width, canvas.height).data.slice();
        let diffBytes = 0;
        let maxDiff = 0;
        for (let i = 0; i < afterStrip.length; i++) {
          const d = Math.abs(afterStrip[i] - afterRedraw[i]);
          if (d > 0) {
            diffBytes++;
            if (d > maxDiff) maxDiff = d;
          }
        }
        return {
          pulsesRan: l.pulseMs.length - pulsesBefore,
          bytes: afterStrip.length,
          diffBytes,
          maxDiff,
        };
      } finally {
        Object.defineProperty(performance, 'now', { configurable: true, value: origNow });
      }
    });

    expect(diff.bytes).toBeGreaterThan(0);
    expect(diff.diffBytes, `maxDiff=${diff.maxDiff} across ${diff.bytes} bytes`).toBe(0);

    // Compare the hover hairline pixel on events-active against events-quiet (direct paintTrack, no base canvas)
    const activeHoverPx = await pixelAt(page, hoverCssX, ga.head + 22);
    await openLab(page, { caseId: 'events-quiet' });
    const gq = await trackGeo(page);
    await page.mouse.move(gq.left + hoverCssX, gq.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up')).toBe('true');
    const quietHoverPx = await pixelAt(page, hoverCssX, gq.head + 22);
    expect(activeHoverPx, 'hover hairline must not double on active track').toEqual(quietHoverPx);
  });
});

test.describe('hit testing marks, cluster pills, motion ticks and drags', () => {
  for (const pointer of ['mouse', 'touch'] as const) {
    test(`tap on a mark, a cluster pill and a motion tick reports the right thing (${pointer})`, async ({ page, browserName }) => {
      const viewport = pointer === 'touch' ? { width: 390, height: 844 } : { width: 1440, height: 900 };

      // 1. Tap on a mark and on a motion tick (events-quiet)
      await openLab(page, { caseId: 'events-quiet', pointer }, {}, viewport);
      const gq = await trackGeo(page);
      const lq = buildTrackItems(visibleEventsOf('events-quiet'), gq.view, pointer, gq.nowUs);
      const personMark = lq.items.find((it) => it.type === 'event' && it.event.id === 'quiet-person') as EventMark;
      const motionTick = lq.motionTicks[0];

      await tapTrack(page, browserName, pointer, gq.left + (personMark.x1 + personMark.x2) / 2, gq.y);
      await tapTrack(page, browserName, pointer, gq.left + (motionTick.x1 + motionTick.x2) / 2, gq.y);

      const quietResult = await page.evaluate(() => {
        const l = (window as LabWindow).swTrackLab!;
        return { commits: l.commits, picks: l.picks.map((p) => p.event.id), clusters: l.clusters.length };
      });
      expect(quietResult).toEqual({ commits: 0, picks: ['quiet-person', motionTick.event.id], clusters: 0 });

      // 2. Tap on a cluster pill (events-clusters) reports cluster with separated target view
      await openLab(page, { caseId: 'events-clusters', pointer }, {}, viewport);
      const gc = await trackGeo(page);
      const lc = buildTrackItems(visibleEventsOf('events-clusters'), gc.view, pointer, gc.nowUs);
      const pill = lc.items.find((it) => it.type === 'cluster') as ClusterPill;
      expect(pill).toBeDefined();

      await tapTrack(page, browserName, pointer, gc.left + (pill.x1 + pill.x2) / 2, gc.y);
      const clusterResult = await page.evaluate(() => {
        const l = (window as LabWindow).swTrackLab!;
        return {
          commits: l.commits,
          picks: l.picks.length,
          clusters: l.clusters.map((c) => ({ count: c.cluster.count, spanUs: c.view.spanUs })),
        };
      });
      expect(clusterResult.commits).toBe(0);
      expect(clusterResult.picks).toBe(0);
      expect(clusterResult.clusters).toHaveLength(1);
      expect(clusterResult.clusters[0].count).toBe(pill.count);
      expect(clusterResult.clusters[0].spanUs).toBeLessThan(gc.view.spanUs);
    });
  }

  test('a drag starting on a mark stays a drag and commits time without picking the mark', async ({ page }) => {
    await openLab(page, { caseId: 'events-quiet', pointer: 'mouse' });
    const g = await trackGeo(page);
    const l = buildTrackItems(visibleEventsOf('events-quiet'), g.view, 'mouse', g.nowUs);
    const mark = l.items.find((it) => it.type === 'event' && it.event.id === 'quiet-vehicle') as EventMark;
    const startX = g.left + (mark.x1 + mark.x2) / 2;

    await page.mouse.move(startX, g.y);
    await page.mouse.down();
    await page.mouse.move(startX + 40, g.y, { steps: 6 });
    await page.waitForTimeout(100);
    await page.mouse.up();

    const result = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { commits: l.commits, picks: l.picks.length, clusters: l.clusters.length };
    });
    expect(result).toEqual({ commits: 1, picks: 0, clusters: 0 });
  });
});

test.describe('preview card over marks and clusters, fixed size across layouts', () => {
  test('fills class icons and detail slots while hovering and dragging over a two-class mark and hovering a cluster', async ({ page }) => {
    await openLab(page, { caseId: 'events-two-classes', model: 'moving' });
    const g = await trackGeo(page);
    const l = buildTrackItems(visibleEventsOf('events-two-classes'), g.view, 'mouse', g.nowUs);
    const pv = l.items[0] as EventMark;
    const markClientX = g.left + (pv.x1 + pv.x2) / 2;

    // 1. Hover over the two-class mark -> person + vehicle icons, headline, "click to open"
    await page.mouse.move(markClientX, g.y);
    await expect
      .poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up'))
      .toBe('true');

    const hoverCard = await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      const icons = [...layer.querySelectorAll('.icons .icon')].map((el) => el.getAttribute('data-cls'));
      return {
        state: layer.getAttribute('data-card-state'),
        label: layer.querySelector('[data-part="label"]')?.textContent ?? '',
        detail: layer.querySelector('[data-part="detail"]')?.textContent ?? '',
        icons,
      };
    });
    expect(hoverCard.state).toBe('event');
    expect(hoverCard.label).toBe('Person and car');
    expect(hoverCard.detail).toContain('click to open');
    expect(hoverCard.icons).toEqual(['person', 'vehicle', 'none']);

    // 2. Drag playhead over the two-class mark -> class icons & event label fill the slots while dragging
    await page.mouse.move(g.left + 80, g.y);
    await page.mouse.down();
    await page.mouse.move(markClientX, g.y, { steps: 6 });
    await expect
      .poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-state'))
      .toBe('event');

    const dragCard = await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      const icons = [...layer.querySelectorAll('.icons .icon')].map((el) => el.getAttribute('data-cls'));
      return {
        state: layer.getAttribute('data-card-state'),
        interaction: layer.getAttribute('data-card-interaction'),
        label: layer.querySelector('[data-part="label"]')?.textContent ?? '',
        detail: layer.querySelector('[data-part="detail"]')?.textContent ?? '',
        icons,
      };
    });
    expect(dragCard.state).toBe('event');
    expect(dragCard.interaction).toBe('drag');
    expect(dragCard.label).toBe('Person and car');
    expect(dragCard.detail.length).toBeGreaterThan(0);
    expect(dragCard.icons).toEqual(['person', 'vehicle', 'none']);
    await page.mouse.up();

    // 3. Hover over a cluster pill -> cluster state, its class or Events, "click to zoom"
    await openLab(page, { caseId: 'events-clusters' });
    const gc = await trackGeo(page);
    const lc = buildTrackItems(visibleEventsOf('events-clusters'), gc.view, 'mouse', gc.nowUs);
    const pill = lc.items.find((it) => it.type === 'cluster') as ClusterPill;
    await page.mouse.move(gc.left + (pill.x1 + pill.x2) / 2, gc.y);
    await expect
      .poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-state'))
      .toBe('cluster');

    const clusterCard = await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      return {
        label: layer.querySelector('[data-part="label"]')?.textContent ?? '',
        detail: layer.querySelector('[data-part="detail"]')?.textContent ?? '',
      };
    });
    expect(clusterCard.label).toMatch(/^(Events|People|Vehicles|Animals|Objects|Camera events|Unknown)$/);
    expect(clusterCard.detail).toBe(`${pill.count} events · click to zoom`);
  });

  const layouts = [
    { name: 'desktop wide', viewport: { width: 1440, height: 900 }, pointer: 'mouse' as const, compact: false, expectLayout: LAYOUT.normal },
    { name: 'phone portrait', viewport: { width: 390, height: 844 }, pointer: 'touch' as const, compact: false, expectLayout: LAYOUT.normal },
    { name: 'phone landscape overlay', viewport: { width: 844, height: 390 }, pointer: 'touch' as const, compact: true, expectLayout: LAYOUT.compact },
  ] as const;

  for (const lay of layouts) {
    test(`card keeps one fixed size while sweeping across event cases (${lay.name})`, async ({ page }) => {
      const cases = ['events-two-classes', 'events-clusters', 'events-selected'];
      const seenSizes = new Set<string>();
      const seenInner = new Set<string>();
      const seenStates = new Set<string>();
      let measured = 0;

      for (const caseId of cases) {
        await openLab(page, { caseId, pointer: lay.pointer, model: 'moving' }, { compact: lay.compact }, lay.viewport);
        const result = await page.evaluate(
          async ({ parts }) => {
            const el = document.querySelector('.sw-gestures') as HTMLElement;
            const rect = el.getBoundingClientRect();
            const y = rect.top + rect.height / 2;
            const card = document.querySelector('.sw-card-layer .sw-card') as HTMLElement;
            const layer = document.querySelector('.sw-card-layer') as HTMLElement;
            const sizes: string[] = [];
            const inners: string[] = [];
            const states: string[] = [];

            const measure = () => {
              if (layer.getAttribute('data-card-up') !== 'true') return;
              const cr = card.getBoundingClientRect();
              sizes.push(`${Math.round(cr.width)}×${Math.round(cr.height)}`);
              inners.push(
                parts
                  .map((p) => {
                    const pr = card.querySelector(`[data-part="${p}"]`)!.getBoundingClientRect();
                    return `${Math.round(pr.left - cr.left)},${Math.round(pr.top - cr.top)},${Math.round(pr.width)},${Math.round(pr.height)}`;
                  })
                  .join(' | '),
              );
              states.push(layer.getAttribute('data-card-state') ?? '');
            };

            const steps = 40;
            const startX = rect.left + 8;
            el.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 1, pointerType: 'mouse', button: 0, buttons: 1, clientX: startX, clientY: y }));
            for (let i = 1; i <= steps; i++) {
              const x = rect.left + 8 + ((rect.width - 16) * i) / steps;
              el.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, pointerType: 'mouse', button: -1, buttons: 1, clientX: x, clientY: y }));
              await new Promise((r) => requestAnimationFrame(r));
              measure();
            }
            el.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 1, pointerType: 'mouse', button: 0, buttons: 0, clientX: rect.right - 8, clientY: y }));
            return { sizes, inners, states };
          },
          { parts: PARTS },
        );
        for (const s of result.sizes) seenSizes.add(s);
        for (const i of result.inners) seenInner.add(i);
        for (const st of result.states) seenStates.add(st);
        measured += result.sizes.length;
      }

      expect(measured).toBeGreaterThan(60);
      expect([...seenSizes]).toEqual([lay.expectLayout.size]);
      expect([...seenInner]).toEqual([lay.expectLayout.inner]);
      expect(seenStates.has('event')).toBe(true);
    });
  }
});

test.describe('repaint cost on the busy 24 h day with events', () => {
  test('measures hover repaint, active pulse strip repaint and full scene draw on the busy 24 h day', async ({ page, browserName }) => {
    // 1. Hover repaint cost on the busy 24 h day with clusters (no active pulse interfering)
    await openLab(page, { caseId: 'events-clusters' });
    const g = await trackGeo(page);
    await page.mouse.move(g.left + 100, g.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up')).toBe('true');

    const hoverFigures = await page.evaluate(
      async ({ x0, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const l = (window as LabWindow).swTrackLab!;
        const from = l.repaintMs.length;
        const scenes0 = l.scenes;
        for (let i = 0; i < 120; i++) {
          el.dispatchEvent(
            new PointerEvent('pointermove', {
              bubbles: true,
              pointerId: 1,
              pointerType: 'mouse',
              clientX: x0 + 4 * (i % 200),
              clientY: y,
              button: -1,
              buttons: 0,
            }),
          );
          await new Promise((r) => requestAnimationFrame(r));
        }
        const repaints = l.repaintMs.slice(from);
        let full = 0;
        for (let i = 0; i < 60; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          full += l.redraw(1)[0];
        }
        return {
          repaints: repaints.length,
          repaintMs: repaints.reduce((a, b) => a + b, 0) / Math.max(1, repaints.length),
          fullMs: full / 60,
          extraScenes: l.scenes - scenes0 - 60,
        };
      },
      { x0: g.left + 100, y: g.y },
    );
    expect(hoverFigures.extraScenes, 'hover moves built no scenes').toBe(0);
    expect(hoverFigures.repaints).toBeGreaterThanOrEqual(30);

    // 2. Pulse dirty-strip repaint cost on the busy 24 h day with dense coverage + clusters + active event
    await openLab(page, { caseId: 'events-busy-active' });
    const startPulse = await page.evaluate(() => {
      const l = (window as LabWindow).swTrackLab!;
      return { scenes: l.scenes, from: l.pulseMs.length };
    });
    await expect
      .poll(async () => page.evaluate((f) => (window as LabWindow).swTrackLab!.pulseMs.length - f, startPulse.from), { timeout: 3_000 })
      .toBeGreaterThanOrEqual(20);

    const pulseFigures = await page.evaluate(
      ({ from, scenes0 }) => {
        const l = (window as LabWindow).swTrackLab!;
        const pulses = l.pulseMs.slice(from);
        const full = l.redraw(60);
        return {
          pulses: pulses.length,
          pulseMs: pulses.reduce((a, b) => a + b, 0) / Math.max(1, pulses.length),
          fullMs: full.reduce((a, b) => a + b, 0) / full.length,
          extraScenes: l.scenes - scenes0 - 60,
        };
      },
      { from: startPulse.from, scenes0: startPulse.scenes },
    );
    expect(pulseFigures.extraScenes, 'pulse ticks built no scenes').toBe(0);
    expect(pulseFigures.pulseMs, 'pulse strip repaint stays well under one frame').toBeLessThan(8);

    console.log(
      `${browserName} busy 24 h with events: hover repaint mean ${hoverFigures.repaintMs.toFixed(3)} ms (${hoverFigures.repaints} samples), ` +
        `pulse strip repaint mean ${pulseFigures.pulseMs.toFixed(3)} ms (${pulseFigures.pulses} samples), ` +
        `full scene draw mean ${pulseFigures.fullMs.toFixed(3)} ms (60 samples)`,
    );
  });

  test('measures scene build and hover repaint on a 1,600-incident 24 h day built through TrackEvents', async ({ page, browserName }) => {
    expect(visibleEventsOf('events-busy-1500').length).toBe(1_600);
    await openLab(page, { caseId: 'events-busy-1500' });
    const g = await trackGeo(page);
    await page.mouse.move(g.left + 100, g.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up')).toBe('true');

    const figures = await page.evaluate(
      async ({ x0, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const l = (window as LabWindow).swTrackLab!;
        const repaintFrom = l.repaintMs.length;
        const scenes0 = l.scenes;
        for (let i = 0; i < 120; i++) {
          el.dispatchEvent(
            new PointerEvent('pointermove', {
              bubbles: true,
              pointerId: 1,
              pointerType: 'mouse',
              clientX: x0 + 4 * (i % 200),
              clientY: y,
              button: -1,
              buttons: 0,
            }),
          );
          await new Promise((r) => requestAnimationFrame(r));
        }
        const repaints = l.repaintMs.slice(repaintFrom);
        const sceneFrom = l.sceneMs.length;
        const full = l.redraw(60);
        const sceneBuilds = l.sceneMs.slice(sceneFrom);
        return {
          repaints: repaints.length,
          repaintMs: repaints.reduce((a, b) => a + b, 0) / Math.max(1, repaints.length),
          sceneBuilds: sceneBuilds.length,
          sceneMs: sceneBuilds.reduce((a, b) => a + b, 0) / Math.max(1, sceneBuilds.length),
          fullMs: full.reduce((a, b) => a + b, 0) / full.length,
          extraScenes: l.scenes - scenes0 - 60,
        };
      },
      { x0: g.left + 100, y: g.y },
    );

    expect(figures.extraScenes, 'hover moves built no scenes').toBe(0);
    expect(figures.repaints).toBeGreaterThanOrEqual(30);
    expect(figures.sceneBuilds).toBe(60);

    console.log(
      `${browserName} 1,600-incident 24 h day: scene build mean ${figures.sceneMs.toFixed(3)} ms (60 samples), ` +
        `hover repaint mean ${figures.repaintMs.toFixed(3)} ms (${figures.repaints} samples), ` +
        `full scene draw mean ${figures.fullMs.toFixed(3)} ms (60 samples)`,
    );
  });

  test('hovering on a live view with the clock ticking builds no track items', async ({ page }) => {
    await openLab(page, { caseId: 'events-busy-1500', clock: 'fast' });
    const g = await trackGeo(page);
    const l = buildTrackItems(visibleEventsOf('events-busy-1500'), g.view, 'mouse', g.nowUs);
    const pill = l.items.find((it) => it.type === 'cluster') as ClusterPill;
    expect(pill).toBeDefined();

    // Rest the mouse over a cluster pill so the cursor flag and hover card are both active
    await page.mouse.move(g.left + (pill.x1 + pill.x2) / 2, g.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-state')).toBe('cluster');
    await expect(page.locator('.sw-gestures')).toHaveAttribute('data-over-event', 'true');

    const start = await page.evaluate(() => {
      const lab = (window as LabWindow).swTrackLab!;
      return { nowChanges: lab.nowChanges, scenes: lab.scenes, itemBuilds: lab.itemBuilds };
    });

    // Pick an x coordinate genuinely clear of every mark, cluster pill and motion tick
    let clearX = -1;
    for (let x = 20; x < g.width - 20; x += 4) {
      if (hitTestTrackLayout(l, x) === null) {
        clearX = x;
        break;
      }
    }
    expect(clearX).toBeGreaterThan(0);

    // Wait for >= 15 live clock ticks while resting AND moving the mouse over empty and occupied spots
    await expect
      .poll(async () => page.evaluate(() => (window as LabWindow).swTrackLab!.nowChanges), { timeout: 3_000 })
      .toBeGreaterThanOrEqual(start.nowChanges + 15);
    await page.mouse.move(g.left + clearX, g.y);
    await expect(page.locator('.sw-gestures')).toHaveAttribute('data-over-event', 'false');
    await page.mouse.move(g.left + (pill.x1 + pill.x2) / 2, g.y);
    await expect(page.locator('.sw-gestures')).toHaveAttribute('data-over-event', 'true');

    const end = await page.evaluate(() => {
      const lab = (window as LabWindow).swTrackLab!;
      return { nowChanges: lab.nowChanges, scenes: lab.scenes, itemBuilds: lab.itemBuilds };
    });
    expect(end.nowChanges - start.nowChanges).toBeGreaterThanOrEqual(15);
    expect(end.scenes - start.scenes, 'live ticks at 24 h built no scenes').toBe(0);
    expect(end.itemBuilds - start.itemBuilds, 'hover on ticking live view must build 0 track item layouts').toBe(0);
  });

  test('measures hover repaint on an active live view with ticking clock (base-canvas route)', async ({ page, browserName }) => {
    await openLab(page, { caseId: 'events-busy-active', clock: 'fast' });
    const g = await trackGeo(page);
    await page.mouse.move(g.left + 100, g.y);
    await expect.poll(async () => page.locator('.sw-card-layer').getAttribute('data-card-up')).toBe('true');

    // Wait for at least one pulse strip and live clock tick before measuring hover across the active base-canvas route
    await expect
      .poll(async () => page.evaluate(() => (window as LabWindow).swTrackLab!.pulseMs.length), { timeout: 2_000 })
      .toBeGreaterThanOrEqual(3);

    const figures = await page.evaluate(
      async ({ x0, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const l = (window as LabWindow).swTrackLab!;
        const repaintFrom = l.repaintMs.length;
        const pulseFrom = l.pulseMs.length;
        const scenes0 = l.scenes;
        const builds0 = l.itemBuilds;
        const ticks0 = l.nowChanges;
        for (let i = 0; i < 120; i++) {
          el.dispatchEvent(
            new PointerEvent('pointermove', {
              bubbles: true,
              pointerId: 1,
              pointerType: 'mouse',
              clientX: x0 + 6 * (i % 180),
              clientY: y,
              button: -1,
              buttons: 0,
            }),
          );
          await new Promise((r) => requestAnimationFrame(r));
        }
        const repaints = l.repaintMs.slice(repaintFrom);
        const pulses = l.pulseMs.slice(pulseFrom);
        return {
          repaints: repaints.length,
          repaintMs: repaints.reduce((a, b) => a + b, 0) / Math.max(1, repaints.length),
          pulses: pulses.length,
          extraScenes: l.scenes - scenes0,
          extraBuilds: l.itemBuilds - builds0,
          nowTicks: l.nowChanges - ticks0,
        };
      },
      { x0: g.left + 80, y: g.y },
    );

    expect(figures.nowTicks, 'live clock was ticking during hover').toBeGreaterThanOrEqual(5);
    expect(figures.extraScenes, 'hover on active live 24 h track built no scenes').toBe(0);
    expect(figures.extraBuilds, 'hover on active live 24 h track built no item layouts').toBe(0);
    expect(figures.repaints).toBeGreaterThanOrEqual(30);

    console.log(
      `${browserName} active-live hover (base-canvas route): hover repaint mean ${figures.repaintMs.toFixed(3)} ms (${figures.repaints} samples), ` +
        `live ticks ${figures.nowTicks}, pulse strips ${figures.pulses}`,
    );
  });
});

test('saves screenshots of the new event lab cases at the three layout sizes (drawn data only)', async ({ page, browserName }) => {
  const dir = process.env.SW_TRACK_SHOTS;
  test.skip(!dir, 'set SW_TRACK_SHOTS to a directory to save the lab screenshots');
  await mkdir(dir!, { recursive: true });

  const shotLayouts = [
    { name: 'wide', viewport: { width: 1440, height: 900 }, pointer: 'mouse' as const, compact: false },
    { name: 'narrow', viewport: { width: 390, height: 844 }, pointer: 'touch' as const, compact: false },
    { name: 'overlay', viewport: { width: 844, height: 390 }, pointer: 'touch' as const, compact: true },
  ] as const;

  for (const caseId of EVENT_CASES) {
    for (const lay of shotLayouts) {
      await openLab(page, { caseId, pointer: lay.pointer }, { compact: lay.compact }, lay.viewport);
      const kept = problems.length;
      await page.screenshot({ path: join(dir!, `${browserName}-${caseId}-${lay.name}.png`) });
      await page.waitForTimeout(40);
      // Playwright's screenshot helper leaves an empty style="" attribute on checkboxes after resetting caret styles.
      await page.evaluate(() => {
        for (const el of document.querySelectorAll('[style=""]')) el.removeAttribute('style');
      });
      if (browserName === 'webkit') {
        const added = problems.splice(kept);
        problems.push(...added.filter((p) => !/style-src|Refused to apply a stylesheet/.test(p)));
      }
    }
  }
});
