// Types for the vendored encoder in `qrcode.js` (Kazuhiko Arase's qrcode-generator 2.0.4, MIT licence), trimmed to
// what that file keeps: Byte mode at error correction level M, and no renderers.

type TypeNumber = 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | 16 | 17 | 18 | 19 | 20
  | 21 | 22 | 23 | 24 | 25 | 26 | 27 | 28 | 29 | 30 | 31 | 32 | 33 | 34 | 35 | 36 | 37 | 38 | 39 | 40;

export interface QRCode {
  addData(data: string): void;
  make(): void;
  getModuleCount(): number;
  isDark(row: number, col: number): boolean;
}

export interface QRCodeFactory {
  (typeNumber: TypeNumber): QRCode;
  /** How Byte mode turns text into bytes; the original keeps the low 8 bits of each UTF-16 unit. */
  stringToBytes(s: string): number[];
}

declare const qrcode: QRCodeFactory;
export default qrcode;
