// The pairing QR code: the invitation's `payload` as compact UTF-8 JSON (api.md: "Encode this
// object as compact UTF-8 JSON in the pairing QR"), encoded by the vendored encoder (`lib/vendor/qrcode.js`) and drawn
// as one SVG path. Plain TypeScript, so the tests decode what it makes without a browser.
import type { PairingPayload } from '../../lib/sw/api';
import qrcode from '../../lib/vendor/qrcode.js';

// Byte mode carries UTF-8 (the encoder's own default keeps only the low byte of each UTF-16 unit).
const utf8 = new TextEncoder();
qrcode.stringToBytes = (text: string) => [...utf8.encode(text)];

/** The text the QR code holds: the payload exactly as the server gave it, as compact JSON. */
export function pairingText(payload: PairingPayload): string {
  return JSON.stringify(payload);
}

/** Opens the full invitation in the native app for the person to review. */
export function pairingLink(payload: PairingPayload): string {
  return `spywake://pair?invitation=${encodeURIComponent(pairingText(payload))}`;
}

/** Copies the same portable invitation that scanning would read. */
export async function copyInvitation(payload: PairingPayload): Promise<void> {
  await navigator.clipboard.writeText(pairingText(payload));
}

/** A QR code's modules, row by row: true for dark. The smallest version that holds `text` at level M. */
export function qrMatrix(text: string): boolean[][] {
  const code = qrcode(0);
  code.addData(text);
  code.make();
  const size = code.getModuleCount();
  return Array.from({ length: size }, (_, row) => Array.from({ length: size }, (_, col) => code.isDark(row, col)));
}

/** The light margin around a QR code, in modules, that readers need (four in the standard). */
export const QUIET = 4;

/** An SVG path of the dark modules, one unit each, offset by the quiet zone: each run along a row is one rectangle. */
export function qrPath(matrix: readonly (readonly boolean[])[]): string {
  const parts: string[] = [];
  matrix.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) {
      if (!row[x]) continue;
      let end = x;
      while (end + 1 < row.length && row[end + 1]) end++;
      parts.push(`M${x + QUIET} ${y + QUIET}h${end - x + 1}v1h-${end - x + 1}z`);
      x = end;
    }
  });
  return parts.join('');
}

/** The code to type, in groups of four ("K7QF 2MXD 9PLA"); signing in drops the spaces. */
export function formatCode(code: string): string {
  return code.replace(/\s+/g, '').replace(/(.{4})(?=.)/g, '$1 ');
}

/** "4:52": the time an invitation has left, or null once it has expired. Both times are the server's, in µs. */
export function timeLeft(expiresUs: number, nowUs: number): string | null {
  const seconds = Math.floor((expiresUs - nowUs) / 1e6);
  if (seconds <= 0) return null;
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}
