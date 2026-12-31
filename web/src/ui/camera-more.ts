// The ⋯ menu in a camera's timeline dock: the Mac app's entries, words and order (`moreMenu` in `LiveView.swift`),
// each only where it does something. Plain TypeScript, tested without a browser.

import { AREA_WORDS } from './area-search';
import { fullScreenButton } from './grid-icons';

export type MoreItem = {
  /** Also its `data-more-<id>` attribute. */
  readonly id: string;
  readonly label: string;
  /** Beside the words: the key that does the same, or how it is set now. */
  readonly hint?: string;
  /** On or off, for an entry that is a switch. */
  readonly checked?: boolean;
  /** Its words for a screen reader, and its tooltip, when they say more. */
  readonly says?: string;
  readonly title?: string;
  readonly amber?: boolean;
  /** It can't be used now; `title` says why. */
  readonly off?: boolean;
  /** Where it goes, for a link. */
  readonly href?: string;
  /** `from`: the ⋯ button, which what it opens hangs from and gives the focus back to. */
  readonly run?: (from: HTMLElement) => void;
};

/** What the screen has now; null or false leaves the entry out. */
export type MoreMenu = {
  readonly stream: { readonly label: string; readonly note: string | null; readonly amber: boolean; readonly open: (from: HTMLElement) => void } | null;
  /** `on` null: a camera without detection has no boxes to be on or off. */
  readonly boxes: { readonly on: boolean | null; readonly open: (from: HTMLElement) => void } | null;
  /** Search an area, where the server and the account allow it. */
  readonly areaSearch: { readonly on: boolean; readonly toggle: () => void } | null;
  /** These two where the timeline's row has no room for them. */
  readonly snapshot: ((from: HTMLElement) => void) | null;
  readonly speed: { readonly label: string; readonly open: (from: HTMLElement) => void } | null;
  /** While an event is chosen, on a server that can search: Events with the ones like it. `off`: why it can't be asked. */
  readonly similar: { readonly off: string | null; readonly run: () => void } | null;
  readonly step: ((direction: 'backward' | 'forward') => void) | null;
  readonly resetZoom: (() => void) | null;
  readonly previousCamera: (() => void) | null;
  readonly nextCamera: (() => void) | null;
  readonly settingsHref: string | null;
  readonly copySettingsLink: ((from: HTMLElement) => void) | null;
  readonly performance: { readonly on: boolean; readonly toggle: () => void } | null;
  /** `on`: the page fills the screen now, so it leaves it. */
  readonly fullScreen: { readonly on: boolean; readonly toggle: () => void } | null;
  readonly back: (() => void) | null;
  readonly keys: (from: HTMLElement) => void;
};

export function moreItems(menu: MoreMenu): MoreItem[] {
  const { stream, boxes, areaSearch, snapshot, speed, similar, step, resetZoom, previousCamera, nextCamera, settingsHref, copySettingsLink, performance, fullScreen, back } = menu;
  const items: (MoreItem | null)[] = [
    stream && {
      id: 'stream', label: `Stream · ${stream.label}`, amber: stream.amber, run: stream.open,
      ...(stream.note ? { says: `Stream · ${stream.label}, ${stream.note}`, title: stream.note } : {}),
    },
    boxes && { id: 'boxes', label: 'Boxes', run: boxes.open, ...(boxes.on === null ? {} : { hint: boxes.on ? 'On' : 'Off' }) },
    areaSearch && { id: 'search-area', label: AREA_WORDS.button, checked: areaSearch.on, run: () => areaSearch.toggle() },
    snapshot && { id: 'snapshot', label: 'Snapshot', hint: 'S', run: snapshot },
    speed && { id: 'speed', label: `Speed · ${speed.label}`, run: speed.open },
    similar && { id: 'similar', label: 'Find similar', ...(similar.off === null ? { run: similar.run } : { off: true, title: similar.off, says: `Find similar, ${similar.off}` }) },
    step && { id: 'previous-frame', label: 'Previous frame', hint: ',', run: () => step('backward') },
    step && { id: 'next-frame', label: 'Next frame', hint: '.', run: () => step('forward') },
    resetZoom && { id: 'reset-zoom', label: 'Reset zoom', run: () => resetZoom() },
    previousCamera && { id: 'previous-camera', label: 'Previous camera', run: () => previousCamera() },
    nextCamera && { id: 'next-camera', label: 'Next camera', run: () => nextCamera() },
    settingsHref ? { id: 'settings', label: 'Camera settings', href: settingsHref } : null,
    copySettingsLink && { id: 'copy-link', label: 'Copy camera settings link', run: copySettingsLink },
    performance && { id: 'performance', label: 'Performance figures', hint: 'I', checked: performance.on, run: () => performance.toggle() },
    fullScreen && { id: 'full-screen', label: fullScreenButton(fullScreen.on).label, hint: 'F', run: () => fullScreen.toggle() },
    back && { id: 'back', label: 'Back', run: () => back() },
    { id: 'keys', label: 'Keyboard shortcuts', hint: '?', run: menu.keys },
  ];
  return items.filter((item) => item !== null);
}
