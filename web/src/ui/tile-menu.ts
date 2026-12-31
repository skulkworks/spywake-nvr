// A tile's right-click menu ("A tile's menu"), as the Mac app's: what it offers and what of it can
// be chosen now. The grid screen does what an entry says.
export type TileEntry = {
  readonly id: 'open' | 'window' | 'snapshot' | 'share' | 'arrange' | 'hide';
  readonly label: string;
  readonly disabled: boolean;
  /** Starts a new group: a line is drawn above it. */
  readonly group?: true;
};

export type TileMenuState = {
  /** The camera has an address to open. */
  readonly opens: boolean;
  /** A live picture is on the tile now. */
  readonly picture: boolean;
  /** This browser can share a picture: otherwise the entry is not there. */
  readonly shares: boolean;
  /** An admin on a server whose cameras can be hidden: otherwise the entry is not there. */
  readonly admin: boolean;
  /** A change can be sent now (the server is there, and this person's access is known). */
  readonly writable: boolean;
};

export function tileEntries(state: TileMenuState): TileEntry[] {
  return [
    { id: 'open', label: 'Open', disabled: !state.opens },
    { id: 'window', label: 'Open in new window', disabled: !state.opens },
    { id: 'snapshot', label: 'Save snapshot', disabled: !state.picture, group: true },
    ...(state.shares ? [{ id: 'share', label: 'Share', disabled: !state.picture } as const] : []),
    { id: 'arrange', label: 'Arrange cameras', disabled: false, group: true },
    ...(state.admin ? [{ id: 'hide', label: 'Hide', disabled: !state.writable } as const] : []),
  ];
}
