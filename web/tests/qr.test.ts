// The pairing QR code: it holds the invitation's payload as compact UTF-8 JSON. Checked
// two ways: decoded by the tests' own decoder (`qr-decode.ts`, written from the standard, independent of the vendored
// encoder), and against a known answer for the API's fixture invitation that Apple's CoreImage QR reader decoded to
// the same text (`qr-check.swift`, run once by hand when the answer was recorded).
import { describe, expect, it, vi } from 'vitest';
import invitation from '../../crates/sw-api/fixtures/invitation.json';
import { copyInvitation, formatCode, pairingLink, pairingText, qrMatrix, qrPath, QUIET, timeLeft } from '../src/ui/settings/qr';
import { decodeQr, reedSolomon } from './qr-decode';

/** The fixture invitation's matrix, one row per line as hexadecimal (the leftmost module is the highest bit). */
const FIXTURE_MATRIX = [
  '1fd523b2e8fee7f',
  '1054b788d47ca41',
  '1740730a079165d',
  '1750a22a414225d',
  '17433c67fae1a5d',
  '10433c4464dcc41',
  '1fd55555555557f',
  '001a33a44f78300',
  '16ebe25fe2b804b',
  '1d90f018551fb85',
  '1c72d3d6d0bac4b',
  '002fac032eaec63',
  '13549756e1e2aa8',
  '00bf031a38cbaca',
  '0ec7269d28d60d8',
  '0237972fb91597c',
  '08e294b690e91ea',
  '1dabafee262a619',
  '0a7f9d050d1b746',
  '0b348a244160251',
  '164669474010d3f',
  '07981df08b071b0',
  '06de05c48cce307',
  '192c9f0ae711f80',
  '0763fe26f18a820',
  '162373e40ae186e',
  '03f3064fd4dc1fa',
  '0f18a21c5805f1e',
  '1555f295586355e',
  '1b1c36c445b8513',
  '15f5db57f1f5df4',
  '1f9d354452397a9',
  '12df4decc394d9d',
  '17ac9694e8be187',
  '02e64d0c95057e0',
  '009790cad88369a',
  '01dd8e0243a8954',
  '1e053ba310f82c2',
  '01722658a8ae818',
  '1dbc024d7ee6a6e',
  '137ccfe5b63faf4',
  '0d259beb4543d72',
  '1854d5f9ed1bb92',
  '1b1bdfa8f14a103',
  '185613fd2c70d66',
  '1e943794e18c109',
  '14d7fd6e920cdfd',
  '1f1e5ddd9b837ea',
  '007e38e7cf0edf8',
  '0018b8e47d71b18',
  '1fd049c56740352',
  '105ad5f44738715',
  '1746706ff6c3df5',
  '1759a93a3e80c82',
  '175da4024df4f0c',
  '104ebed0225c051',
  '1fd074bb6616c50',
];

const hexRows = (matrix: readonly (readonly boolean[])[]) =>
  matrix.map((row) => BigInt('0b' + row.map((dark) => (dark ? '1' : '0')).join('')).toString(16).padStart(15, '0'));

describe('the pairing QR code', () => {
  it('holds the fixture invitation’s payload as compact UTF-8 JSON, and decodes back to it', () => {
    const text = pairingText(invitation.payload);
    expect(text).toBe('{"origin":"https://recorder.example:8443","installation_id":"00000000-0000-4000-8000-000000000001",'
      + '"spki_sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","code":"fixture-invitation"}');
    const decoded = decodeQr(qrMatrix(text));
    expect(decoded.level).toBe('M');
    expect(JSON.parse(decoded.text)).toEqual(invitation.payload);
    expect(decoded.text).toBe(text);
  });

  it('carries the full invitation in an app link', () => {
    const payload = { ...invitation.payload, origin: 'https://überwachung.example:8443', code: 'a +&#%' };
    const link = new URL(pairingLink(payload));
    expect(link.protocol).toBe('spywake:');
    expect(link.hostname).toBe('pair');
    expect(link.searchParams.get('invitation')).toBe(pairingText(payload));
  });

  it('matches the known answer that another reader decoded', () => {
    expect(hexRows(qrMatrix(pairingText(invitation.payload)))).toEqual(FIXTURE_MATRIX);
  });

  it('carries text beyond ASCII as UTF-8, and longer payloads in larger versions', () => {
    const payload = { ...invitation.payload, origin: 'https://überwachung.example:8443', code: 'x'.repeat(60) };
    const decoded = decodeQr(qrMatrix(pairingText(payload)));
    expect(JSON.parse(decoded.text)).toEqual(payload);
    expect(decoded.version).toBeGreaterThan(10);
  });

  it('the decoder itself: refuses a damaged code rather than reading it wrong', () => {
    const matrix = qrMatrix(pairingText(invitation.payload)).map((row) => [...row]);
    // A data module in the bottom-right corner, outside every function pattern.
    const last = matrix.length - 1;
    matrix[last][last] = !matrix[last][last];
    expect(() => decodeQr(matrix)).toThrow(/error correction|Mode|format/);
    // Reed–Solomon against the standard's worked example (ISO/IEC 18004 annex I: "01234567", version 1-M).
    expect(reedSolomon([0x10, 0x20, 0x0c, 0x56, 0x61, 0x80, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11], 10))
      .toEqual([0xa5, 0x24, 0xd4, 0xc1, 0xed, 0x36, 0xc7, 0x87, 0x2c, 0x55]);
  });

  it('draws one rectangle per run of dark modules, inside the quiet zone', () => {
    const path = qrPath([[true, true, false], [false, true, false], [true, false, true]]);
    expect(path).toBe(`M${QUIET} ${QUIET}h2v1h-2zM${QUIET + 1} ${QUIET + 1}h1v1h-1zM${QUIET} ${QUIET + 2}h1v1h-1zM${QUIET + 2} ${QUIET + 2}h1v1h-1z`);
  });

  it('the code in groups of four, and the time left', () => {
    expect(formatCode('K7QF2MXD9PLA')).toBe('K7QF 2MXD 9PLA');
    expect(formatCode('abcdefghij')).toBe('abcd efgh ij');
    expect(timeLeft(1_800_000_300_000_000, 1_800_000_008_000_000)).toBe('4:52');
    expect(timeLeft(1_800_000_300_000_000, 1_800_000_299_500_000)).toBeNull();
    expect(timeLeft(1_800_000_300_000_000, 1_800_000_300_000_000)).toBeNull();
  });
});

it('copies the exact text encoded in the invitation QR', async () => {
  const writeText = vi.fn(async (_text: string) => {});
  const clipboard = { writeText };
  vi.stubGlobal('navigator', { clipboard });
  try {
    await copyInvitation(invitation.payload);
    expect(writeText).toHaveBeenCalledExactlyOnceWith(decodeQr(qrMatrix(pairingText(invitation.payload))).text);
  } finally {
    vi.unstubAllGlobals();
  }
});
