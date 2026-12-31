import { defineConfig } from '@playwright/test';
import base, { chromeLaunchOptions } from './playwright.config';

export default defineConfig({
  ...base,
  testMatch: ['**/grid.bench.ts', '**/grid-start.bench.ts'],
  workers: 1,
  projects: process.env.SW_BENCH_HEADFUL === '1' ? [
    { name: 'chrome-visible', use: { channel: 'chrome', browserName: 'chromium', headless: false, launchOptions: chromeLaunchOptions } },
  ] : base.projects,
  use: { ...base.use, viewport: { width: 1600, height: 1450 }, deviceScaleFactor: 2,
    trace: 'off', screenshot: 'off', video: 'off' },
});
