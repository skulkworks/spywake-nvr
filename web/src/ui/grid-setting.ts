// This device's grid as this browser keeps it for a server and user: the layout, or none for Fit
// all, and the picture setting, Fill or Whole picture. One small module reads and writes it, for the grid screen and
// for Settings → This device, so both keep the record alike and a write in one shows in the other at once.
import { writable, type Readable } from 'svelte/store';
import { forgetRefused, refusedLayout, rememberRefused } from './arrange-mode';
import { layoutStorageKey, parseLayout, parsePictures, serializeGrid, type PictureFit, type SavedLayout } from './grid';
import { readSavedLayout } from './grid-screen';

/** What is kept: the layout (null: Fit all) and how the tiles show their pictures. */
export type StoredGrid = { readonly layout: SavedLayout | null; readonly pictures: PictureFit };

type Reader = () => Pick<Storage, 'getItem'> | undefined;
type Writer = () => Pick<Storage, 'setItem' | 'removeItem'> | undefined;

const writes = writable(0);

/** Counts the writes made in this page, so a grid on screen reads the record again after Settings changes it. */
export const gridWrites: Readable<number> = { subscribe: writes.subscribe };

/** The record's text: what this page could not store, kept in memory until it is reloaded, else storage's. */
export function readGridText(storage: Reader, installationId: string, userId: string): string | null {
  const kept = refusedLayout(layoutStorageKey(installationId, userId));
  return kept !== undefined ? kept : readSavedLayout(storage, installationId, userId);
}

/** The record from its text: no text, or text that cannot be read, is Fit all with Fill. */
export function parseGrid(text: string | null): StoredGrid {
  return { layout: text === null ? null : parseLayout(text), pictures: parsePictures(text) };
}

/** This device's grid for a server and user. */
export function readGrid(storage: Reader, installationId: string, userId: string): StoredGrid {
  return parseGrid(readGridText(storage, installationId, userId));
}

/**
 * Stores this device's grid; Fit all with Fill removes the key, so a device that never changed anything stores
 * nothing. Returns whether the browser kept it: when it refuses (storage full or blocked), the record is kept in memory
 * for the rest of the page load and read from there.
 */
export function writeGrid(storage: Writer, installationId: string, userId: string, grid: StoredGrid): boolean {
  const key = layoutStorageKey(installationId, userId);
  const text = serializeGrid(grid.layout, grid.pictures);
  let kept = false;
  try {
    const target = storage();
    if (target) {
      if (text === null) target.removeItem(key);
      else target.setItem(key, text);
      kept = true;
    }
  } catch {
    kept = false;
  }
  if (kept) forgetRefused(key);
  else rememberRefused(key, text);
  writes.update((count) => count + 1);
  return kept;
}

/**
 * What a partial write starts from: the record in storage as it is now, which another tab may have changed since; this
 * page's refused record only while storage cannot be read. The refused record stays what this
 * page shows until a write is kept (`readGridText`).
 */
function partialBase(storage: () => Storage | undefined, installationId: string, userId: string): StoredGrid {
  let text: string | null;
  try {
    const target = storage();
    if (!target) return readGrid(storage, installationId, userId);
    text = target.getItem(layoutStorageKey(installationId, userId));
  } catch {
    return readGrid(storage, installationId, userId);
  }
  return parseGrid(text);
}

/**
 * Sets the picture setting alone, keeping the layout as it is stored now (Settings → This device, and Done when only
 * Pictures changed, so a layout another tab saved meanwhile is kept).
 */
export function writePictures(storage: () => Storage | undefined, installationId: string, userId: string, pictures: PictureFit): boolean {
  const stored = partialBase(storage, installationId, userId);
  return writeGrid(storage, installationId, userId, { layout: stored.layout, pictures });
}

/** Sets the layout alone (null: Fit all), keeping the picture setting as it is stored now (Done when only it changed). */
export function writeLayout(storage: () => Storage | undefined, installationId: string, userId: string, layout: SavedLayout | null): boolean {
  const stored = partialBase(storage, installationId, userId);
  return writeGrid(storage, installationId, userId, { layout, pictures: stored.pictures });
}
