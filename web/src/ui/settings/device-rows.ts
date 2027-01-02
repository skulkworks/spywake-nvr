// The names and help of Settings → This device's rows, used by the page and by the search (`sections.ts`). The Mac and
// iOS app has the same groups, names, help and defaults (`ViewerSettingsControl.swift`); both clients' tests read
// `shared-fixtures/device-settings.json`, so a change here has to be made there too.

type DeviceRow = { readonly title: string; readonly help: string };

/** Live picture's help, with how long live is held: this browser's own measure once it has one. */
export const livePictureHelp = (held = 'about 0.2 s'): string =>
  `Boxes exact holds live back as long as boxes take to arrive, ${held}. On a slow connection it holds it up to 2 s, so that it plays evenly. Picture soonest never holds it, and boxes trail moving things.`;

/** Where this device's grid layout is kept; the page follows it with what the layout is. */
export const LAYOUT_KEPT = 'Yours on this server, on this device';

export const DEVICE_ROWS = {
  'tile-activity': { title: 'Activity on camera tiles', help: 'While a person, vehicle or animal event is going on, its camera’s tile is outlined in that colour and names the class.' },
  'grid-picture': { title: 'Grid picture', help: 'Fill fills each tile, cutting off edges of the picture when it has to. Whole shows the whole picture, with black where it doesn’t reach.' },
  'grid-layout': { title: 'Grid layout', help: `${LAYOUT_KEPT}, with Reset to Fit All.` },
  readout: { title: 'Performance figures', help: 'What each picture plays and how well, on the grid and on a camera.' },
  'camera-picture': { title: 'Camera picture', help: 'Fill fills the space, cutting off edges of the picture when it has to. Whole shows the whole picture, with black where it doesn’t reach. A phone or tablet held upright always shows it whole.' },
  'live-picture': { title: 'Live picture', help: livePictureHelp() },
  'show-boxes': { title: 'Show boxes', help: 'Drawn round what the server finds, on the grid and on a camera.' },
  'box-classes': { title: 'Classes', help: 'Which classes boxes are drawn for.' },
  'snapshot-boxes': { title: 'Include boxes in snapshots', help: 'Boxes are drawn on the saved picture, as on screen.' },
  'show-camera-text': { title: 'Show camera text', help: 'The text set for each camera, such as its name and the time, drawn on its picture.' },
  'snapshot-camera-text': { title: 'Include camera text in snapshots', help: 'Drawn on the saved picture, also when it isn’t shown on screen.' },
  'keyboard-shortcuts': { title: 'Keyboard shortcuts', help: 'Every key and what it does.' },
} as const satisfies Record<string, DeviceRow>;
