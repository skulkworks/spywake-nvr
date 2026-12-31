// Sharing a picture through the system's own sheet, where the browser has one that takes files (Safari, Chrome on most
// systems; not Firefox on a computer).
type Sharing = Pick<Navigator, 'share' | 'canShare'>;

const png = (blob: Blob, name: string) => new File([blob], name, { type: 'image/png' });

export function sharesPictures(browser: Partial<Sharing> = navigator): boolean {
  try { return browser.share !== undefined && browser.canShare?.({ files: [png(new Blob(), 'picture.png')] }) === true; } catch { return false; }
}

/** Whether it went; closing the sheet is no failure. */
export async function sharePicture(blob: Blob, name: string, browser: Sharing = navigator): Promise<boolean> {
  try { await browser.share({ files: [png(blob, name)] }); } catch (error) { return error instanceof DOMException && error.name === 'AbortError'; }
  return true;
}
