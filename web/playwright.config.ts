import { defineConfig } from '@playwright/test';

const netLog = process.env.SW_CHROME_NET_LOG;
export const chromeLaunchOptions = {
  args: [
    '--proxy-server=http://127.0.0.1:9',
    '--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1',
    '--disable-quic',
    // A spec never plays anything out loud.
    '--mute-audio',
    ...(netLog ? [`--log-net-log=${netLog}`] : []),
  ],
};

export default defineConfig({
  testDir: './tests/e2e',
  testMatch: '**/*.spec.ts',
  timeout: 100_000,
  workers: 1,
  reporter: 'list',
  use: { ignoreHTTPSErrors: true, trace: { mode: 'retain-on-failure', screenshots: false, snapshots: false } },
  projects: [
    { name: 'chrome', use: { channel: 'chrome', browserName: 'chromium', launchOptions: chromeLaunchOptions } },
    { name: 'webkit', use: { browserName: 'webkit' } },
  ],
});
