// The top bar's, the grid's and the camera screen's icons, drawn for this client as paths on a 20 × 20 box (stroke 1.6, round ends). Each reads as the Mac
// app's icon for the same thing; Apple's own symbols may not be used outside its platforms.
export const ICONS = {
  boxes: 'M2.8 6.3V5.2a2.4 2.4 0 0 1 2.4-2.4h1.1M13.7 2.8h1.1a2.4 2.4 0 0 1 2.4 2.4v1.1M17.2 13.7v1.1a2.4 2.4 0 0 1-2.4 2.4h-1.1M6.3 17.2H5.2a2.4 2.4 0 0 1-2.4-2.4v-1.1',
  boxesOff: 'M10 2.1a7.9 7.9 0 1 0 0 15.8 7.9 7.9 0 0 0 0-15.8M6.4 8.4v-1a1 1 0 0 1 1-1h1M11.6 6.4h1a1 1 0 0 1 1 1v1M13.6 11.6v1a1 1 0 0 1-1 1h-1M8.4 13.6h-1a1 1 0 0 1-1-1v-1',
  performance: 'M4.4 15.6a7.6 7.6 0 1 1 11.2 0M10 11.4l3.4-4.2M10 5.4v.1M5.2 10.4h.1M14.8 10.4h-.1M6.6 7h.1',
  fullScreen: 'M2.9 7.9v-5h5M2.9 2.9l5.7 5.7M17.1 12.1v5h-5M17.1 17.1l-5.7-5.7',
  fullScreenExit: 'M8.8 3.8v5h-5M8.8 8.8 2.9 2.9M11.2 16.2v-5h5M11.2 11.2l5.9 5.9',
  timeline: 'M1.5 7.5H6M14 7.5h4.5M1.5 11.5h2M6.5 11.5h.5M14 11.5h2M1.5 15.5H7M14 15.5h4.5M10.25 6V18M8.15 2.2h4.2v1.7l-2.1 2.2-2.1-2.2zM9.4 3.4h1.7M10.25 3.4v1.4',
  /** A panel at the right: a camera's own events, beside its picture. */
  sidePanel: 'M3.8 3.3h12.4a2.5 2.5 0 0 1 2.5 2.5v8.4a2.5 2.5 0 0 1-2.5 2.5H3.8a2.5 2.5 0 0 1-2.5-2.5V5.8a2.5 2.5 0 0 1 2.5-2.5M12 3.3v13.4M14.8 6.7h1.2M14.8 9.2h1.2M14.8 11.7h1.2',
  /** A camera's sound: a speaker with waves, and the same struck through. */
  sound: 'M2.6 7.9h2.7l3.9-3.2v10.6l-3.9-3.2H2.6zM12 7.7a3.4 3.4 0 0 1 0 4.6M14.6 5.3a6.8 6.8 0 0 1 0 9.4',
  soundOff: 'M7.2 6.3l2-1.6v3.7M9.2 11.6v3.7l-3.9-3.2H2.6V7.9h2.3M12 7.7a3.4 3.4 0 0 1 .8 3M14.6 5.3a6.8 6.8 0 0 1 1.3 7.7M3.2 3.2l13.6 13.6',
  /** Talking through a camera: the person's own microphone, as in every call app. */
  talk: 'M10 2.6a2.5 2.5 0 0 0-2.5 2.5v4.6a2.5 2.5 0 0 0 5 0V5.1A2.5 2.5 0 0 0 10 2.6M5 9.4a5 5 0 0 0 10 0M10 14.4v3M7.2 17.4h5.6',
  /** Search an area: a dashed box with a magnifying glass at its corner. */
  searchArea: 'M2.6 5.4V4.1a1.5 1.5 0 0 1 1.5-1.5h1.3M8 2.6h2.6M13.2 2.6h1.3A1.5 1.5 0 0 1 16 4.1v1.3M2.6 8v2.6M2.6 13.2v1.3A1.5 1.5 0 0 0 4.1 16h1.3M12.4 9a3.4 3.4 0 1 0 0 6.8 3.4 3.4 0 0 0 0-6.8M14.9 14.9 17.6 17.6',
  arrange: 'M10 2v16M2 10h16M7.9 4.1 10 2l2.1 2.1zM7.9 15.9 10 18l2.1-2.1zM4.1 7.9 2 10l2.1 2.1zM15.9 7.9 18 10l-2.1 2.1z',
  options: 'M10 2.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15M6.6 10h.1M10 10h.1M13.4 10h.1',
  open: 'M3.6 3.8h12.8a2 2 0 0 1 2 2v8.4a2 2 0 0 1-2 2H3.6a2 2 0 0 1-2-2V5.8a2 2 0 0 1 2-2M8.4 7.6v4.8l4-2.4zM9.4 9.2v1.6l1.3-.8z',
  window: 'M4.4 9V5.7a2.2 2.2 0 0 1 2.2-2.2h9.6a2.2 2.2 0 0 1 2.2 2.2v7.1a2.2 2.2 0 0 1-2.2 2.2H9.6M7.3 6.4h.1M9.7 6.4h.1M12.1 6.4h.1M4.4 12.2v5.2M1.8 14.8H7',
  snapshot: 'M3.4 5.6h1.9c.5 0 1-.2 1.3-.6l.9-1.1c.3-.4.7-.5 1.1-.5h2.8c.4 0 .8.2 1.1.5l.9 1.1c.3.4.8.6 1.3.6h1.9a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H3.4a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2M10 7.5a3.4 3.4 0 1 0 0 6.8 3.4 3.4 0 0 0 0-6.8M15.7 8.2h.1',
  /** Enhance: a wand with stars. */
  enhance: 'M16.8 17.3 8 8.5M9.4 7.1 7.1 9.4M8 8.5l-.9-.9a1 1 0 0 1 0-1.4l.1-.1a1 1 0 0 1 1.4 0l9 9a1 1 0 0 1 0 1.4l-.1.1a1 1 0 0 1-1.4 0zM4 9.6v3M5.5 11.1h-3M12 2.2v2.6M13.3 3.5h-2.6M4 2.4v2.8M5.4 3.8H2.6',
  /** An enhanced picture or its original: one arrow each way. */
  compare: 'M17.2 6.6H3M6.4 3.2 3 6.6 6.4 10M2.8 13.4H17M13.6 10l3.4 3.4-3.4 3.4',
  visible: 'M1.4 10S4.9 4.2 10 4.2s8.6 5.8 8.6 5.8-3.5 5.8-8.6 5.8S1.4 10 1.4 10M10 7.1a2.9 2.9 0 1 1 0 5.8 2.9 2.9 0 0 1 0-5.8M10 8a2 2 0 1 0 0 4 2 2 0 0 0 0-4',
  hide: 'M8.3 4.4A8.6 8.6 0 0 1 10 4.2c5.1 0 8.6 5.8 8.6 5.8a15.6 15.6 0 0 1-2.6 3.2M13 15a8.2 8.2 0 0 1-3 .8C4.9 15.8 1.4 10 1.4 10a15.6 15.6 0 0 1 3.9-4.1M7.4 8.7a2.9 2.9 0 0 0 3.9 3.9M8.4 9.7a2 2 0 0 0 1.9 1.9M3.4 3.4l13.2 13.2',
  /** Live, on a phone held upright: a dot with waves at both sides. */
  live: 'M10 9.1a.9.9 0 1 0 0 1.8.9.9 0 0 0 0-1.8M7.2 7.2a4 4 0 0 0 0 5.6M12.8 7.2a4 4 0 0 1 0 5.6M4.6 4.6a7.6 7.6 0 0 0 0 10.8M15.4 4.6a7.6 7.6 0 0 1 0 10.8',
  tick: 'M4.5 10.5l3.5 3.5 7.5-8',
  cameras: 'M4 5.5h7A1.5 1.5 0 0 1 12.5 7v6a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 13V7A1.5 1.5 0 0 1 4 5.5M12.5 9l5-2.5v7l-5-2.5',
  events: 'M10 2.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15M10 5.6V10H6.4',
  settings: 'M8.3 4.7L8.7 2.5L11.3 2.5L11.7 4.7L12.6 5.0L14.4 3.8L16.2 5.6L15.0 7.4L15.3 8.3L17.5 8.7L17.5 11.3L15.3 11.7L15.0 12.6L16.2 14.4L14.4 16.2L12.6 15.0L11.7 15.3L11.3 17.5L8.7 17.5L8.3 15.3L7.4 15.0L5.6 16.2L3.8 14.4L5.0 12.6L4.7 11.7L2.5 11.3L2.5 8.7L4.7 8.3L5.0 7.4L3.8 5.6L5.6 3.8L7.4 5.0zM10 7.4a2.6 2.6 0 1 0 0 5.2 2.6 2.6 0 0 0 0-5.2',
  /** Home and Away: a house, and somebody walking. No shield, lock or bell, which would promise an alarm. */
  home: 'M2.4 9.6 10 3l7.6 6.6M4.4 8v7.4a1.2 1.2 0 0 0 1.2 1.2h8.8a1.2 1.2 0 0 0 1.2-1.2V8M8.2 16.4v-4.2h3.6v4.2',
  away: 'M11.4 1.7a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3M6.2 9.8l1.6-2.7 3-.9.9 2.4 2.9 1.2M10.8 6.2l-1.6 5 2.6 2.3.9 4.6M9.2 11.2l-.7 3.2-2.9 3.5',
  /** An arrow down into a tray: the camera's Save. */
  save: 'M7.6 6.8H6a2.5 2.5 0 0 0-2.5 2.5v5.6A2.5 2.5 0 0 0 6 17.4h8a2.5 2.5 0 0 0 2.5-2.5V9.3A2.5 2.5 0 0 0 14 6.8h-1.6M10 2.2V12M6.9 8.9 10 12l3.1-3.1',
  /** The same with the arrow up: Share. */
  share: 'M7.6 6.8H6a2.5 2.5 0 0 0-2.5 2.5v5.6A2.5 2.5 0 0 0 6 17.4h8a2.5 2.5 0 0 0 2.5-2.5V9.3A2.5 2.5 0 0 0 14 6.8h-1.6M10 12V2.2M6.9 5.3 10 2.2l3.1 3.1',
  /** Two links of a chain: a clip sent with a link. */
  link: 'M8.3 11.7a3.2 3.2 0 0 0 4.6.1l2.7-2.7a3.25 3.25 0 0 0-4.6-4.6l-1.4 1.4M11.7 8.3a3.2 3.2 0 0 0-4.6-.1l-2.7 2.7a3.25 3.25 0 0 0 4.6 4.6l1.4-1.4',
  back: 'M3.4 11A6.6 6.6 0 1 0 10 4.4H7.4M10.4 1.4l-3 3 3 3',
  forward: 'M16.6 11A6.6 6.6 0 1 1 10 4.4h2.6M9.6 1.4l3 3-3 3',
  /** The previous and next event: a bar and a triangle, filled as Play is. */
  previousEvent: 'M4.2 5.7a.7.7 0 0 1 .7-.7h.6a.7.7 0 0 1 .7.7v8.6a.7.7 0 0 1-.7.7h-.6a.7.7 0 0 1-.7-.7zM15.8 5v10L7.4 10z',
  nextEvent: 'M15.8 5.7a.7.7 0 0 0-.7-.7h-.6a.7.7 0 0 0-.7.7v8.6a.7.7 0 0 0 .7.7h.6a.7.7 0 0 0 .7-.7zM4.2 5v10l8.4-5z',
  calendar: 'M4.6 3.3h10.8a2 2 0 0 1 2 2v9.4a2 2 0 0 1-2 2H4.6a2 2 0 0 1-2-2V5.3a2 2 0 0 1 2-2M3 4.6h14M3 5.6h14M8.7 9.1h.1M11.2 9.1h.1M13.8 9.1h.1M6.1 11.4h.1M8.7 11.4h.1M11.2 11.4h.1M13.8 11.4h.1M6.1 13.7h.1M8.7 13.7h.1M11.2 13.7h.1',
  /** Several days: a tick over the calendar's corner. */
  calendarDays: 'M9.4 16.7H4.6a2 2 0 0 1-2-2V5.3a2 2 0 0 1 2-2h10.8a2 2 0 0 1 2 2v4.4M3 4.6h14M3 5.6h14M8.7 9.1h.1M11.2 9.1h.1M13.8 9.1h.1M6.1 11.4h.1M8.7 11.4h.1M11.2 11.4h.1M6.1 13.7h.1M8.7 13.7h.1M12.2 15.2l2.1 2.1 4-4.5',
  /** Three sliders: the Events filters. */
  filters: 'M2.4 5h8.4M14.6 5h3M12.7 3.6a1.4 1.4 0 1 0 0 2.8 1.4 1.4 0 0 0 0-2.8M2.4 10h1.9M8.1 10h9.5M6.2 8.6a1.4 1.4 0 1 0 0 2.8 1.4 1.4 0 0 0 0-2.8M2.4 15h8.4M14.6 15h3M12.7 13.6a1.4 1.4 0 1 0 0 2.8 1.4 1.4 0 0 0 0-2.8',
  /** A magnifying glass: the search field on the Events screen. */
  search: 'M8.8 3a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8.8 3M13.1 13.1 17 17',
} as const;

/** The full screen button, for whether the page fills the screen now: what it does next, and its icon. The apps' `FullScreenButton` is the same. */
export function fullScreenButton(full: boolean): { readonly label: string; readonly icon: string } {
  return full ? { label: 'Exit full screen', icon: ICONS.fullScreenExit } : { label: 'Full screen', icon: ICONS.fullScreen };
}
