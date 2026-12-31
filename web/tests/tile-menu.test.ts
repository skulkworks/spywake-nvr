import { describe, expect, it } from 'vitest';
import { sharePicture, sharesPictures } from '../src/ui/share-picture';
import { tileEntries, type TileMenuState } from '../src/ui/tile-menu';

const READY: TileMenuState = { opens: true, picture: true, shares: true, admin: true, writable: true };
const off = (state: Partial<TileMenuState>) => tileEntries({ ...READY, ...state }).filter((entry) => entry.disabled).map((entry) => entry.id);

describe('a tile’s right-click menu', () => {
  it('has the Mac app’s entries in its order, then Hide for an admin', () => {
    expect(tileEntries(READY).map((entry) => entry.label)).toEqual(['Open', 'Open in new window', 'Save snapshot', 'Share', 'Arrange cameras', 'Hide']);
    expect(tileEntries({ ...READY, admin: false }).map((entry) => entry.id)).toEqual(['open', 'window', 'snapshot', 'share', 'arrange']);
    expect(tileEntries({ ...READY, shares: false }).map((entry) => entry.id)).not.toContain('share');
    expect(off({})).toEqual([]);
  });

  it('turns off what can’t be done now', () => {
    expect(off({ picture: false })).toEqual(['snapshot', 'share']);
    expect(off({ opens: false })).toEqual(['open', 'window']);
    expect(off({ writable: false })).toEqual(['hide']);
  });
});

it('shares a picture as a file, where the browser takes files; closing the sheet is no failure', async () => {
  expect(sharesPictures({})).toBe(false);
  expect(sharesPictures({ share: async () => {}, canShare: () => false })).toBe(false);
  const sent: ShareData[] = [];
  const browser = { canShare: () => true, share: async (data?: ShareData) => { sent.push(data!); } };
  expect(sharesPictures(browser)).toBe(true);
  expect(await sharePicture(new Blob(['x']), 'Porch.png', browser)).toBe(true);
  expect(sent[0].files![0]).toMatchObject({ name: 'Porch.png', type: 'image/png' });
  const ending = (name: string) => sharePicture(new Blob(), 'a.png', { ...browser, share: async () => { throw new DOMException('', name); } });
  expect([await ending('AbortError'), await ending('NotAllowedError')]).toEqual([true, false]);
});
