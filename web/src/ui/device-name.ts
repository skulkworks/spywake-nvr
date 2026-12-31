// The device name sent with an invitation code, made from the browser and the system without asking.
// Renaming is a Settings matter; this only has to be recognisable in the owner's device list.

const BROWSERS: readonly [RegExp, string][] = [
  // Order matters: Edge, Opera and Samsung Internet also carry "Chrome/", and Chrome carries "Safari/".
  [/\b(?:Edg|EdgA|EdgiOS)\//, 'Edge'],
  [/\b(?:OPR|OPiOS)\/|\bOpera\b/, 'Opera'],
  [/\bSamsungBrowser\//, 'Samsung Internet'],
  [/\b(?:Firefox|FxiOS)\//, 'Firefox'],
  [/\b(?:HeadlessChrome|Chrome|CriOS|Chromium)\//, 'Chrome'],
  [/\bVersion\/[\d.]+.*\bSafari\/|\b(?:iPhone|iPad|iPod)\b.*\bAppleWebKit\//, 'Safari'],
];

function systemName(userAgent: string, touchPoints: number): string | undefined {
  if (/\b(?:iPhone|iPod)\b/.test(userAgent)) return 'iPhone';
  if (/\biPad\b/.test(userAgent)) return 'iPad';
  // iPadOS Safari asks for desktop pages by default and then reads as a Mac; only the touch screen gives it away.
  if (/\bMacintosh\b/.test(userAgent)) return touchPoints > 1 ? 'iPad' : 'Mac';
  if (/\bAndroid\b/.test(userAgent)) return 'Android';
  if (/\bCrOS\b/.test(userAgent)) return 'ChromeOS';
  if (/\bWindows\b/.test(userAgent)) return 'Windows';
  if (/\bLinux\b/.test(userAgent)) return 'Linux';
  return undefined;
}

/** "Safari on iPhone", "Chrome on Mac", "Firefox", "Browser on Linux" or, knowing nothing, "Web browser". */
export function deviceName(userAgent: string, touchPoints = 0): string {
  const browser = BROWSERS.find(([pattern]) => pattern.test(userAgent))?.[1];
  const system = systemName(userAgent, touchPoints);
  if (browser && system) return `${browser} on ${system}`;
  if (browser) return browser;
  if (system) return `Browser on ${system}`;
  return 'Web browser';
}
