import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, type BrowserContext, type Page } from '@playwright/test';
import { root } from './fixture';

// Camera pictures for the screenshots taken for the owner: the illustrated sample scenes in
// web/src/assets/samples, rendered to PNG at test time by the test's own browser, so they are never out of step with
// the drawings and no rendered copy is kept in the repository. Each SVG is read from disk and drawn as an image on a
// blank page in a context of its own that loads nothing: every request from it is refused. Only the screenshot tests
// use these; behaviour tests keep their generated stills.

/** The sample scenes used as camera pictures, and their sizes in pixels. */
export const SAMPLE_STILLS = {
  'carport-person': { width: 1280, height: 720 },
  yard: { width: 1280, height: 720 },
  'yard-4x3': { width: 960, height: 720 },
  porch: { width: 1280, height: 720 },
} as const;
export type SampleStill = keyof typeof SAMPLE_STILLS;

const rendered = new Map<SampleStill, Promise<Buffer>>();

/** `name` rendered to a PNG by the browser behind `context`, once per test worker. */
export function sampleStill(context: BrowserContext, name: SampleStill): Promise<Buffer> {
  let still = rendered.get(name);
  if (!still) {
    still = render(context, name);
    rendered.set(name, still);
  }
  return still;
}

async function render(context: BrowserContext, name: SampleStill): Promise<Buffer> {
  const browser = context.browser();
  if (!browser) throw new Error('Sample stills are rendered in a browser of their own context.');
  const svg = await readFile(join(root, 'web/src/assets/samples', `${name}.svg`));
  const { width, height } = SAMPLE_STILLS[name];
  const blank = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 1 });
  try {
    await blank.route('**/*', (route) => route.abort());
    const page = await blank.newPage();
    await page.setContent('<!doctype html><style>html, body { margin: 0; background: #000; } img { display: block; }</style><img alt="">');
    await page.locator('img').evaluate(async (image: HTMLImageElement, { source, width, height }) => {
      image.width = width;
      image.height = height;
      image.src = source;
      await image.decode();
    }, { source: `data:image/svg+xml;base64,${svg.toString('base64')}`, width, height });
    return await page.screenshot({ type: 'png' });
  } finally {
    await blank.close();
  }
}

/**
 * A camera's picture in Settings, whichever way the page asks for it: a stored still (`/cameras/{id}/picture`) or,
 * on a server with `cameras.frame`, its recent frame (`/cameras/{id}/frame`). Tests that stand in their own picture
 * route this, so the page never shows a picture from the fixture's video.
 */
export const CAMERA_PICTURE = /\/v0\/cameras\/[^/]+\/(?:picture|frame)(\?|$)/;

/**
 * Whether a console error (its text and the address it came from) is a camera thumbnail's frame look answered 404 or
 * 409. The thumbnail shows words for it; a browser logs it as a failed load. The server answers 409 when the camera
 * isn't sending, and checks the grant and the camera again after a look waits for its decode, so a look in flight
 * when access changes or the camera is removed or stopped is refused.
 */
export function frameRefused(text: string, url: string): boolean {
  return /status of 40[49] \((Not Found|Conflict)\)/.test(text) && /^https?:\/\/[^/]+\/v0\/cameras\/[^/]+\/frame\?/.test(url);
}

/**
 * A console allowance for the one frame request at `url` that a test fails on purpose (a network error, or an answer
 * given up): it matches a console error only with that address, whatever the browser's words for it.
 */
export function failedOnPurpose(url: string): RegExp {
  return new RegExp(`\\(${url.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\)$`);
}

/** A stand-in answer to `CAMERA_PICTURE`: `body` as the picture, with the frame's time header a frame answer has. */
export function standInPicture(body: Buffer, contentType = 'image/png') {
  return { status: 200, contentType, body, headers: { 'X-Frame-Us': String(Date.now() * 1000), 'Cache-Control': 'no-store' } };
}

/** Which sample scene the still route last answered each camera's picture with, by camera ID. */
export type ServedStills = ReadonlyMap<string, SampleStill>;

/**
 * Answers every camera picture request in `context` with a sample scene: `scenes` by camera ID, `fallback` for any
 * other camera. Returns what it served, for `expectSampleStills`.
 */
export async function routeSampleStills(context: BrowserContext, scenes: Readonly<Record<string, SampleStill>>, fallback: SampleStill): Promise<ServedStills> {
  const stills = new Map<SampleStill, Buffer>();
  for (const name of new Set([...Object.values(scenes), fallback])) stills.set(name, await sampleStill(context, name));
  const served = new Map<string, SampleStill>();
  await context.route(CAMERA_PICTURE, (route) => {
    const camera = decodeURIComponent(new URL(route.request().url()).pathname.split('/')[3]);
    const scene = scenes[camera] ?? fallback;
    served.set(camera, scene);
    return route.fulfill(standInPicture(stills.get(scene)!));
  });
  return served;
}

/**
 * Before a screenshot: the camera pictures on the page (each `[data-camera-still]` image) are of exactly the cameras
 * in `expected`, each has finished decoding at its scene's size, and the route served each camera the scene expected
 * for it. A generated still, or a scene for the wrong camera, fails here.
 */
export async function expectSampleStills(page: Page, served: ServedStills, expected: Readonly<Record<string, SampleStill>>) {
  const shown = async () => page.locator('[data-camera-still] img').evaluateAll(async (images: HTMLImageElement[]) => {
    await Promise.all(images.map((image) => image.decode().catch(() => undefined)));
    return images.map((image) => ({
      // A frame is shown from an object URL: the camera is the still's own.
      camera: image.closest<HTMLElement>('[data-still-of]')?.dataset.stillOf ?? '',
      size: image.complete && image.naturalWidth > 0 ? `${image.naturalWidth}×${image.naturalHeight}` : 'not decoded',
    }));
  });
  const want = (camera: string) => {
    const scene = expected[camera];
    return scene ? `${camera} ${scene} ${SAMPLE_STILLS[scene].width}×${SAMPLE_STILLS[scene].height}` : `${camera} not expected`;
  };
  const sorted = (list: string[]) => [...new Set(list)].sort();
  await expect.poll(async () => sorted((await shown()).map(({ camera, size }) => `${camera} ${served.get(camera) ?? 'not served'} ${size}`)), { timeout: 20_000 })
    .toEqual(sorted(Object.keys(expected).map(want)));
}
