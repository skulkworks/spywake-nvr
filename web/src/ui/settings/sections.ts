// The Settings sections, who sees each, the attention each can show beside its name in
// the sidebar, and search over the rows of the sections a person may see. Plain TypeScript: the pages themselves are
// registered in `pages.ts`, so this is tested without a browser.
//
// Registration points for the other settings pages:
// - a section's rows for search: its `rows` below (title, help, and words people may search for);
// - a section's page and its attention: `pages.ts`;
// - a sub-page under a section (a camera's page, a preset): the section's page reads `segments` after its own.
import { CLIP_LINKS_LIST_CAPABILITY } from '../clip-links';
import { AWAY_HELP, AWAY_OFFERED, AWAY_TITLE } from './away';
import { HOME_AND_AWAY, MODES_CAPABILITY } from '../house-mode';
import { DEVICE_ROWS } from './device-rows';
import { DOWN_WATCH_HELP, DOWN_WATCH_OFFERED, DOWN_WATCH_TITLE } from './down-watch';
import { OWN_NAME_HELP, OWN_NAME_OFFERED, OWN_NAME_TITLE } from './own-name';
import { PLUS_OFFERED } from './plus';

/** The names service's domain, shown in the remote access switch. */
const NAMES_DOMAIN = 'spywake.me';
export const NAME_SWITCH_TITLE = `Use a ${NAMES_DOMAIN} name`;
export const NAME_SWITCH_HELP = 'A web address your browser trusts without a warning. Opening a port on your router needs it.';
export const OUTSIDE_SWITCH_TITLE = 'Reach this server from outside your home';
export const PORT_SWITCH_TITLE = 'Open a port for browsers';
export const PORT_SWITCH_HELP = 'For watching in a browser away from home. It opens a port on your router. The apps don’t need it.';

export type SectionId =
  | 'cameras' | 'recording' | 'detection' | 'notifications' | 'viewing' | 'storage' | 'backup' | 'people' | 'links' | 'server' | 'plus'
  | 'device' | 'account';

/** A row search can find: its ID on its page (`data-settings-row`), title, help line, and other words for it. */
export type SearchRow = {
  readonly id: string;
  readonly title: string;
  readonly help?: string;
  readonly words?: readonly string[];
  /** The server capability the row's control needs: without it, search doesn't offer the row. */
  readonly capability?: string;
};

export type Section = {
  readonly id: SectionId;
  readonly label: string;
  /** The page's one-line description under its title. */
  readonly description: string;
  /** The sidebar part: what an admin sets for everyone, or what this browser keeps for itself. */
  readonly part: 'server' | 'device';
  /** Admins only, everyone, or viewers only (Account). */
  readonly audience: 'admin' | 'everyone' | 'viewer';
  /** The server capability the whole section needs: without it, the section isn't there. */
  readonly capability?: string;
  /** The icon's path data on the 20 px grid. */
  readonly icon: string;
  readonly rows: readonly SearchRow[];
};

const ICONS = {
  camera: '<rect x="2.5" y="5.5" width="11" height="9" rx="2"/><path d="M13.5 9l4-2.5v7l-4-2.5"/>',
  rec: '<circle cx="10" cy="10" r="7"/><circle cx="10" cy="10" r="3" fill="currentColor" stroke="none"/>',
  scan: '<path d="M3.5 7V5a1.5 1.5 0 0 1 1.5-1.5h2M13 3.5h2A1.5 1.5 0 0 1 16.5 5v2M16.5 13v2a1.5 1.5 0 0 1-1.5 1.5h-2M7 16.5H5A1.5 1.5 0 0 1 3.5 15v-2"/><circle cx="10" cy="7.6" r="1.7"/><path d="M7 14c0-1.9 1.3-3.2 3-3.2s3 1.3 3 3.2"/>',
  bell: '<path d="M5.5 13.5V9a4.5 4.5 0 0 1 9 0v4.5l1.5 1.5H4z"/><path d="M8.5 17h3"/>',
  eye: '<path d="M2.5 10s2.8-5 7.5-5 7.5 5 7.5 5-2.8 5-7.5 5-7.5-5-7.5-5z"/><circle cx="10" cy="10" r="2.3"/>',
  drive: '<rect x="3" y="5" width="14" height="10" rx="2"/><path d="M3 11.5h14"/><circle cx="13.6" cy="13.3" r=".6" fill="currentColor"/>',
  backup: '<path d="M10 16V8.5M7 11.2l3-3 3 3"/><path d="M6 14.5a3.7 3.7 0 0 1-.6-7.3A5 5 0 0 1 15 8.3a3.2 3.2 0 0 1-.6 6.2"/>',
  people: '<circle cx="7.5" cy="7" r="2.5"/><path d="M3 16c0-2.8 2-4.6 4.5-4.6S12 13.2 12 16"/><circle cx="13.8" cy="7.6" r="2"/><path d="M13.3 11.5c2.2 0 3.7 1.6 3.7 4"/>',
  links: '<path d="M8.3 11.7a3.2 3.2 0 0 0 4.6.1l2.7-2.7a3.25 3.25 0 0 0-4.6-4.6l-1.4 1.4M11.7 8.3a3.2 3.2 0 0 0-4.6-.1l-2.7 2.7a3.25 3.25 0 0 0 4.6 4.6l1.4-1.4"/>',
  server: '<rect x="3.5" y="3.5" width="13" height="5.5" rx="1.5"/><rect x="3.5" y="11" width="13" height="5.5" rx="1.5"/><circle cx="6.5" cy="6.2" r=".7" fill="currentColor"/><circle cx="6.5" cy="13.8" r=".7" fill="currentColor"/>',
  plus: '<circle cx="10" cy="10" r="7"/><path d="M10 6.8v6.4M6.8 10h6.4"/>',
  device: '<rect x="2.5" y="4" width="15" height="9.5" rx="1.5"/><path d="M1.5 16h17"/>',
  account: '<circle cx="10" cy="7" r="3"/><path d="M4 17c0-3.3 2.7-5.5 6-5.5s6 2.2 6 5.5"/>',
} as const;

/** Every section in the sidebar's order: This server's, then This device, then Account for a viewer. */
export const SECTIONS: readonly Section[] = [
  {
    id: 'cameras', label: 'Cameras', part: 'server', audience: 'admin', icon: ICONS.camera,
    description: 'Changes here apply on every device signed in to this server.',
    rows: [
      { id: 'states', title: 'Active, Hidden or Disabled', help: 'Whether each camera is shown in the grid, records, detects events and notifies.', words: ['state', 'hide', 'disable', 'turn off'] },
      { id: 'remove', title: 'Remove a camera', help: 'Takes the camera off every device and deletes its footage and events.', words: ['delete'] },
      { id: 'order', title: 'Camera order', help: 'The order of the grid, the camera list and Events, for everyone.', words: ['order', 'sort', 'arrange', 'drag', 'move'] },
      { id: 'add', title: 'Add Cameras', help: 'Finds cameras on this network and adds them.', words: ['discover', 'find', 'onvif', 'new camera', 'scan'] },
      { id: 'camera-video', title: 'Camera video', help: 'Each camera’s codec, picture size, frame rate and bitrate, and changing them on the camera, on the camera’s own page.',
        words: ['codec', 'h.264', 'h.265', 'h264', 'h265', 'hevc', 'resolution', 'size', 'fps', 'frame rate', 'bitrate', 'cbr', 'vbr', 'quality', 'key picture', 'keyframe', 'gop', 'smart codec', 'clock', 'title', 'osd', 'ntp', 'time server', 'encoder', 'video plan'] },
      { id: 'camera-sound', title: 'Microphone', help: 'Hearing a camera live and recording its sound, for each camera on its own page.', words: ['sound', 'record', 'delete sound', 'audio', 'mic', 'hear', 'listen', 'volume', 'mute'], capability: 'media.sound' },
      { id: 'camera-levels', title: 'Microphone and speaker volume', help: 'How loud a camera’s own microphone and speaker are, and how much noise it takes out, on the camera’s own page.', words: ['sound', 'audio', 'mic', 'gain', 'noise reduction', 'denoise', 'hiss', 'loud', 'speaker', 'talk'], capability: 'cameras.sound_levels' },
      { id: 'camera-speaker', title: 'Speaker', help: 'Talking through a camera that has a speaker, who can, and who did, on the camera’s own page.', words: ['talk', 'speak', 'voice', 'two-way', 'intercom', 'announce', 'speaker'], capability: 'camera.talk' },
    ],
  },
  {
    id: 'recording', label: 'Recording', part: 'server', audience: 'admin', icon: ICONS.rec,
    description: 'What every camera records and how long it’s kept, unless the camera follows a preset or has its own settings.',
    rows: [
      { id: 'record', title: 'Record', help: 'Which streams record, all the time or around events.', words: ['mode', 'continuous', 'incidents', 'around events', 'live only', 'main', 'sub'] },
      { id: 'timed-stills', title: 'Full-size stills', help: 'Full-size pictures from the main stream on a timer.', words: ['timed stills', 'every 10 seconds', 'every 30 seconds', 'every 60 seconds', 'stills'], capability: 'stills.timed' },
      { id: 'before-event', title: 'Before an event', help: 'Footage kept from before an event starts.', words: ['pre-roll', 'preroll', 'pre roll'] },
      { id: 'after-event', title: 'After an event', help: 'Footage kept after an event ends.', words: ['post-roll', 'postroll', 'post roll'] },
      { id: 'keep-footage', title: 'Keep footage', help: 'How long footage is kept before the server deletes it.', words: ['retention', 'days', 'delete', 'age', 'how long'] },
      { id: 'use-at-most', title: 'Use at most', help: 'The most space each camera’s stream may use.', words: ['size', 'space', 'gb', 'tb', 'cap', 'limit', 'bytes'] },
      { id: 'save-to', title: 'Save to', help: 'The footage location each stream records to.', words: ['location', 'drive', 'folder', 'disk', 'storage'] },
      { id: 'presets', title: 'Presets', help: 'Several recording values at once, for the cameras that follow them.', words: ['preset', 'template', 'new preset'] },
      { id: 'own', title: 'Cameras with their own recording settings', help: 'Each camera that sets its own values, with Use Defaults.', words: ['use defaults', 'own value', 'override'] },
    ],
  },
  {
    id: 'detection', label: 'Detection', part: 'server', audience: 'admin', icon: ICONS.scan,
    description: 'How the server finds people, vehicles and animals. Every camera follows these unless it has its own.',
    rows: [
      { id: 'model', title: 'Model', help: 'The detector package the server uses, with its version and licence.', words: ['detector', 'rf-detr', 'models install', 'licence', 'license'] },
      { id: 'runs-on', title: 'Runs on', help: 'Which part of the server’s computer does the detecting.', words: ['gpu', 'neural engine', 'ane', 'compute', 'processor', 'graphics card'] },
      { id: 'now', title: 'Detector now', help: 'Running, slowed down, behind or stopped, on how many cameras, and how far behind.', words: ['status', 'running', 'behind', 'slowed down', 'can’t keep up', 'stopped', 'looks a second'] },
      { id: 'search', title: 'Search events in words', help: 'Finds events by what their pictures show, and others that look like one.', words: ['find', 'find similar', 'words', 'model', 'download', 'siglip', 'neural engine'] },
      { id: 'detect', title: 'Detect people, vehicles and animals', help: 'Turn off to keep recording without looking for events.', words: ['detection', 'analysis', 'turn off'] },
      { id: 'detected-by', title: 'Who detects', help: 'Spywake, or a camera that finds people and vehicles itself: on each camera’s own page.', words: ['onvif', 'camera detection', 'analytics', 'metadata', 'boxes', 'smart events'], capability: 'analysis.camera_detection' },
      { id: 'schedule', title: 'How often to look', help: 'More often finds fast things sooner and uses more of the server’s computer.', words: ['schedule', 'gate', 'steady', 'once a second', 'twice a second'] },
      { id: 'stills', title: 'Stills', help: 'Small pictures for the timeline between events.', words: ['preview', 'pictures', 'every 10 seconds', 'cadence', 'timeline'] },
      { id: 'records', title: 'Starts a recording', help: 'What makes a recording start: people, vehicles, animals or a kind of them, and plain motion.', words: ['record classes', 'motion', 'person', 'people', 'vehicle', 'animal', 'cat', 'dog', 'trigger'] },
      { id: 'motion-notifies', title: 'Plain motion sends notifications', words: ['motion', 'notify', 'alert'] },
      { id: 'advanced', title: 'Advanced detection', help: 'Stream analysed, picture proportions, burned-in clock and name, overlapping boxes, false boxes.', words: ['main stream', 'sub stream', 'aspect', 'overlay', 'clock', 'duplicate', 'iou', 'false boxes'] },
      { id: 'own-detection', title: 'Cameras with their own detection settings', help: 'Each camera with what it sets, and Use Defaults.', words: ['use defaults', 'own value', 'override'] },
    ],
  },
  {
    id: 'notifications', label: 'Notifications', part: 'server', audience: 'admin', icon: ICONS.bell,
    description: 'Rules choose which events notify. Each rule sends to a phone app or another service.',
    rows: [
      { id: 'home-away', title: HOME_AND_AWAY, help: 'Alerts are quiet while somebody is in, except from the rules you choose. Who can switch, and the last switches.', words: ['mode', 'at home', 'empty house', 'leave', 'leaving', 'vacation', 'holiday', 'last switched'], capability: MODES_CAPABILITY },
      { id: 'rules', title: 'Rules', help: 'Which events notify, on which cameras and zones, when, and how often.', words: ['also when home', 'when away', 'times', 'notify', 'alert', 'push', 'person', 'people', 'vehicle', 'animal', 'motion', 'schedule', 'night', 'cooldown', 'at most once'] },
      { id: 'send-to', title: 'Send to', help: 'Where notifications go: a phone app through ntfy or Pushover, or another service through a webhook or MQTT.', words: ['ntfy', 'pushover', 'webhook', 'mqtt', 'broker', 'topic', 'channel', 'receiver', 'phone', 'signing secret', 'token', 'header', 'home assistant'] },
      { id: 'send-test', title: 'Send Test', help: 'Sends one test notification, to check a place to send to works.', words: ['test notification', 'failing', 'working'] },
      { id: 'recent', title: 'Recent notifications', help: 'The last notifications sent, and whether each arrived.', words: ['deliveries', 'delivered', 'failed', 'history', 'show all'] },
    ],
  },
  {
    id: 'viewing', label: 'Viewing', part: 'server', audience: 'admin', icon: ICONS.eye,
    description: 'How events, boxes and camera text are shown on every device signed in to this server.',
    rows: [
      { id: 'not-moving', title: 'Not moving', help: 'Faint keeps a parked car from competing with someone walking past it.', words: ['boxes', 'parked', 'still', 'stationary', 'faint', 'hide'] },
      { id: 'not-moving-labels', title: 'Labels when not moving', help: 'Off keeps parked cars and other things that sit still quiet. Point at a box to see its label.' },
      { id: 'labels', title: 'Labels', help: 'PERSON, or PERSON 91%.', words: ['boxes', 'class', 'confidence', 'percent'] },
      { id: 'tile-boxes', title: 'Boxes on grid tiles', help: 'Labels too on tiles 480 px wide and wider. Smaller tiles never show boxes.', words: ['grid', 'tiles', 'boxes', '320'] },
      { id: 'plain-motion', title: 'Plain motion', help: 'Motion with no person, vehicle or animal: a faint mark on the timeline, listed in Events, or hidden.', words: ['motion', 'movement', 'wind', 'shadows', 'faint mark', 'listed', 'hidden', 'events'] },
      { id: 'plain-motion-tiles', title: 'Plain motion lights tiles', help: 'Plain motion outlines a camera’s tile too, more faintly, with MOTION.', words: ['grid', 'tiles', 'outline'] },
      { id: 'camera-text', title: 'Camera text', help: 'The name, the time and other text drawn on every camera’s picture.', words: ['overlay', 'overlays', 'date', 'clock', 'timestamp', 'caption', 'label', 'font', 'font style', 'letters', 'rounded', 'bold', 'custom', 'default'] },
      { id: 'text-in-video', title: 'Text the cameras add to their video', help: 'Turns off the clock and the name the cameras write into the picture themselves.', words: ['overlay', 'overlays', 'osd', 'burned in', 'burnt in', 'burn', 'timestamp', 'date', 'title', 'watermark', 'twice', 'double', 'remove'], capability: 'video.camera_text' },
    ],
  },
  {
    id: 'storage', label: 'Storage', part: 'server', audience: 'admin', icon: ICONS.drive,
    description: 'Where footage, stills and the index are kept, and how long they last.',
    rows: [
      { id: 'footage', title: 'Footage locations', help: 'Where footage is recorded, how full each drive is and about how many days it holds.', words: ['drive', 'disk', 'volume', 'folder', 'space', 'days', 'add location', 'not connected', 'external'] },
      { id: 'keep-free', title: 'Keep free', help: 'Before the drive gets this full, the oldest footage is deleted to make room.', words: ['reserve', 'free space', 'full'] },
      { id: 'images', title: 'Stills and event pictures', help: 'Where the stills and event pictures are kept, and their size.', words: ['images', 'pictures', 'snapshots', 'stills folder'] },
      { id: 'stills-cap', title: 'Keep stills up to', help: 'Past this, the oldest stills go first.', words: ['stills space', 'preview', 'limit', 'gb'] },
      { id: 'timed-stills-cap', title: 'Full-size stills', help: 'How much space full-size stills may use across all cameras.', words: ['timed stills', 'full-size', 'space', 'limit', 'cap', 'gb'], capability: 'stills.timed' },
      { id: 'move-images', title: 'Move stills to another folder', help: 'On the server’s computer, with the server stopped.', words: ['images move', 'move'] },
      { id: 'index', title: 'Index', help: 'Where the index of the footage is kept, and its size.', words: ['database', 'data folder'] },
      { id: 'footage-cap', title: 'Footage cap', help: 'The most footage the default footage folder may hold, set on the server’s computer.', words: ['quota', 'limit', 'storage quota'] },
      { id: 'segment-length', title: 'Footage segments', help: 'How long each footage file is, set on the server’s computer.', words: ['segment length', 'segment'] },
    ],
  },
  {
    id: 'backup', label: 'Backup', part: 'server', audience: 'admin', icon: ICONS.backup, capability: 'backup.v1',
    description: 'Copies of your events, kept somewhere else.',
    rows: [
      { id: 'backup-places', title: 'Where copies go', help: 'Another disk, a network folder or online storage that gets a copy of every event.', words: ['backup', 'online', 'cloud', 'offsite', 's3', 'b2', 'backblaze', 'r2', 'cloudflare', 'wasabi', 'bucket', 'copy', 'external', 'disk', 'drive', 'nas', 'network', 'folder', 'stolen', 'theft'] },
      { id: 'backup-events', title: 'What is copied', help: 'Which kinds of event are copied, and from which cameras.', words: ['backup', 'people', 'vehicles', 'animals', 'motion', 'cameras'] },
      { id: 'backup-keep', title: 'Keep copies for', help: 'How long copies are kept before the server deletes them.', words: ['backup', 'days', 'retention', 'delete', 'how long'] },
      { id: 'backup-upload', title: 'Uploading', help: 'How much of the line online copies may use, and which video is sent.', words: ['backup', 'upload', 'limit', 'speed', 'bandwidth', 'online', 'quality'], capability: 'backup.online.v1' },
      { id: 'backup-key', title: 'Your backup key', help: 'What opens the online copies.', words: ['backup', 'key', 'encryption', 'encrypted', 'password', 'locked', 'online'], capability: 'backup.online.v1' },
    ],
  },
  {
    id: 'people', label: 'People', part: 'server', audience: 'admin', icon: ICONS.people,
    description: 'Who can sign in, what each person can see, and the devices they use.',
    rows: [
      { id: 'people', title: 'People', help: 'Each person, their role, and the cameras they can see live and in recordings.', words: ['person', 'user', 'admin', 'viewer', 'access', 'grants', 'permissions', 'add person', 'remove'] },
      { id: 'sign-in-device', title: 'Sign in a new device', help: 'A QR code and a code to type, for a phone, tablet or browser.', words: ['pair', 'pairing', 'invite', 'invitation', 'qr'] },
      { id: 'devices', title: 'Devices', help: 'Every signed-in device, when it was added and when it signs out.', words: ['sign out', 'phone', 'browser', 'tablet'] },
      { id: 'keys', title: 'Integration keys', help: 'Let another service watch cameras. A key can never change settings.', words: ['api', 'token', 'key', 'revoke', 'home assistant'] },
    ],
  },
  {
    id: 'links', label: 'Shared links', part: 'server', audience: 'admin', icon: ICONS.links, capability: CLIP_LINKS_LIST_CAPABILITY,
    description: 'Clips that were sent from this server with a link, and can still be watched.',
    rows: [
      { id: 'shared-links', title: 'Links that are out', help: 'Who made each, when it stops and how often it was opened, with Copy Link and End Link.', words: ['share', 'send', 'clip', 'url', 'revoke', 'stop'] },
    ],
  },
  {
    id: 'server', label: 'Server', part: 'server', audience: 'admin', icon: ICONS.server,
    description: 'About this server, its health, and its settings file.',
    rows: [
      { id: 'version', title: 'Version', help: 'The version of Spywake this server runs.', words: ['about', 'build', 'release'] },
      { id: 'address', title: 'Address', help: 'The address this browser reaches the server at.', words: ['url', 'https'] },
      { id: 'time-zone', title: 'Time zone', help: 'The server’s time zone. Every time in Spywake is shown in it.', words: ['timezone', 'clock'] },
      { id: 'time-format', title: 'Time format', help: 'How every time of day is written, on every device and in emails.', words: ['clock', '24-hour', '12-hour', 'am', 'pm', 'hours'] },
      { id: 'running-for', title: 'Running for', help: 'How long the server has been running.', words: ['uptime', 'started'] },
      { id: 'health-recording', title: 'Recording health', help: 'Whether the server is recording, with Restart.', words: ['restart', 'running', 'status'] },
      { id: 'health-storage', title: 'Storage health', help: 'Whether every footage location is available.', words: ['drive', 'connected', 'status'] },
      { id: 'health-detection', title: 'Detection health', help: 'Whether the detector is keeping up.', words: ['detector', 'behind', 'status'], capability: 'analysis.v1' },
      { id: 'health-index', title: 'Index health', help: 'Whether the index of the footage is ready.', words: ['database', 'checking', 'status'] },
      { id: 'watch-away', title: AWAY_TITLE, help: AWAY_HELP, words: ['remote access', 'outside', 'away from home', 'internet'], capability: AWAY_OFFERED },
      { id: 'spywake-name', title: NAME_SWITCH_TITLE, help: NAME_SWITCH_HELP, words: ['remote access', 'https', 'dns', 'certificate'] },
      { id: 'own-name', title: OWN_NAME_TITLE, help: OWN_NAME_HELP, words: ['domain', 'address', 'url', 'custom', 'vanity', 'spywake.me'], capability: OWN_NAME_OFFERED },
      { id: 'spywake-outside', title: PORT_SWITCH_TITLE, help: PORT_SWITCH_HELP, words: ['remote access', 'outside', 'internet', 'port forward'], capability: AWAY_OFFERED },
      { id: 'settings-file', title: 'Settings file', help: 'Export the server’s settings to a file, or import one, which shows what would change first.', words: ['backup', 'export', 'import', 'restore', 'toml', 'configuration', 'config'] },
      { id: 'listen', title: 'Listening on', help: 'The address and port the server answers on, set on the server’s computer.', words: ['listen', 'port', 'bind'] },
      { id: 'origin', title: 'Origin', help: 'The HTTPS address devices use to reach the server, set on the server’s computer.', words: ['https', 'url', 'hostname'] },
      { id: 'data-folder', title: 'Data folder', help: 'Where the server keeps its settings and the index, set on the server’s computer.', words: ['data dir', 'data directory'] },
      { id: 'segment-length', title: 'Footage segments', help: 'How long each footage file is, set on the server’s computer.', words: ['segment length', 'segment'] },
      { id: 'footage-cap', title: 'Footage cap', help: 'The most footage the default footage folder may hold, set on the server’s computer.', words: ['quota', 'limit', 'storage quota'] },
    ],
  },
  {
    id: 'plus', label: 'Spywake+', part: 'server', audience: 'admin', icon: ICONS.plus, capability: PLUS_OFFERED,
    description: 'Alerts in the Spywake apps, watching from away, clips sent with a link and a name of your own, for this server and everyone who uses it.',
    rows: [
      { id: 'plus-key', title: 'Spywake+ key', help: 'The key from your subscription.', words: ['subscription', 'subscribe', 'licence', 'license', 'plus', 'pay', 'renew', 'expired'] },
      { id: 'down-watch', title: DOWN_WATCH_TITLE, help: DOWN_WATCH_HELP, words: ['offline', 'outage', 'power cut', 'notify', 'notification', 'monitor'], capability: DOWN_WATCH_OFFERED },
    ],
  },
  {
    id: 'device', label: 'This device', part: 'device', audience: 'everyone', icon: ICONS.device,
    description: 'Kept in this browser only. Your other devices keep their own.',
    rows: [
      { id: 'tile-activity', ...DEVICE_ROWS['tile-activity'], words: ['outline', 'detection'], capability: 'analysis.v1' },
      { id: 'grid-picture', ...DEVICE_ROWS['grid-picture'], words: ['fit', 'crop', 'zoom', 'tile'] },
      { id: 'grid-layout', ...DEVICE_ROWS['grid-layout'], words: ['arrange', 'columns', 'reset', 'framed', 'layout'] },
      { id: 'readout', ...DEVICE_ROWS.readout, words: ['stats', 'statistics', 'fps', 'decoder', 'frames', 'readout'] },
      { id: 'camera-picture', ...DEVICE_ROWS['camera-picture'], words: ['fit', 'crop', 'zoom'] },
      { id: 'live-picture', ...DEVICE_ROWS['live-picture'], words: ['hold', 'delay', 'latency', 'alignment'], capability: 'analysis.v1' },
      { id: 'show-boxes', ...DEVICE_ROWS['show-boxes'], words: ['detection', 'overlay'], capability: 'analysis.v1' },
      { id: 'box-classes', ...DEVICE_ROWS['box-classes'], words: ['people', 'vehicles', 'animals', 'other'], capability: 'analysis.v1' },
      { id: 'snapshot-boxes', ...DEVICE_ROWS['snapshot-boxes'], words: ['save'], capability: 'analysis.v1' },
      { id: 'show-camera-text', ...DEVICE_ROWS['show-camera-text'], words: ['clock', 'date', 'overlay', 'overlays'] },
      { id: 'snapshot-camera-text', ...DEVICE_ROWS['snapshot-camera-text'], words: ['save', 'overlay', 'overlays'] },
      { id: 'keyboard-shortcuts', ...DEVICE_ROWS['keyboard-shortcuts'], words: ['keys', 'shortcut', 'seek', 'play'] },
      { id: 'sign-out', title: 'Signed in as', help: 'Who this browser is signed in as, with Sign Out.', words: ['sign out', 'log out', 'logout', 'account'] },
    ],
  },
  {
    id: 'account', label: 'Account', part: 'device', audience: 'viewer', icon: ICONS.account,
    description: 'What you can see on this server, and your devices.',
    rows: [
      { id: 'what-you-can-see', title: 'What you can see', help: 'The cameras you can watch live and in recordings. An admin of this server decides.', words: ['cameras', 'grants', 'access', 'live', 'recordings', 'permissions'] },
      { id: 'your-devices', title: 'Your devices', help: 'Every device you’re signed in on, when it was added and when it signs out.', words: ['sign out', 'phone', 'tablet', 'browser'] },
      { id: 'server-address', title: 'Address', help: 'The address this browser reaches the server at.', words: ['url', 'https', 'server'] },
      { id: 'server-time-zone', title: 'Time zone', help: 'The server’s time zone. Every time in Spywake is shown in it.', words: ['timezone', 'clock', 'server'] },
    ],
  },
];

export type Role = 'admin' | 'viewer';

/** The sections a person with `role` sees on a server with `capabilities`, in order: an admin every section but Account, a viewer This device and Account. Somebody visiting a demo has no account, and nothing about one. */
export function visibleSections(role: Role | null, capabilities: readonly string[] = [], demo = false): Section[] {
  if (demo) {
    return SECTIONS.filter((section) => section.audience === 'everyone')
      .map((section) => ({ ...section, rows: section.rows.filter((row) => row.id !== 'sign-out') }));
  }
  const there = SECTIONS.filter((section) => !section.capability || capabilities.includes(section.capability));
  if (role === null) return there.filter((section) => section.audience === 'everyone');
  return there.filter((section) => section.audience === 'everyone' || section.audience === role);
}

/** Older Settings addresses that name a section another way. */
const ALIASES: Readonly<Record<string, SectionId>> = { 'this-device': 'device' };

/**
 * Which section an address under /settings names: `segments[0]`, or none for /settings itself. Unknown names are
 * `unknown`; a section the person may not see is `hidden` (a viewer following an admin's link).
 */
export function sectionFor(segments: readonly string[], role: Role | null, capabilities: readonly string[] = [], demo = false):
  | { readonly kind: 'root' }
  | { readonly kind: 'section'; readonly section: Section; readonly rest: readonly string[] }
  | { readonly kind: 'hidden'; readonly section: Section }
  | { readonly kind: 'unknown' } {
  if (!segments.length) return { kind: 'root' };
  const id = ALIASES[segments[0]] ?? segments[0];
  const section = SECTIONS.find((each) => each.id === id);
  if (!section || (section.capability && !capabilities.includes(section.capability))) return { kind: 'unknown' };
  if (!visibleSections(role, capabilities, demo).some((each) => each.id === section.id)) return { kind: 'hidden', section };
  return { kind: 'section', section, rest: segments.slice(1) };
}

// --- Attention -------------------------------------------------------------------------------------------------

/** How a section asks for attention in the sidebar: none, an amber dot, a red dot. */
type AttentionLevel = 'none' | 'amber' | 'red';
/** What a section publishes: a count shown beside its name (null for none) and a level. */
export type Attention = { readonly count: number | null; readonly level: AttentionLevel };
export const NO_ATTENTION: Attention = { count: null, level: 'none' };

/** The words a screen reader hears for a section's attention, after its name. */
export function attentionWords(attention: Attention): string {
  const parts: string[] = [];
  if (attention.count !== null) parts.push(String(attention.count));
  if (attention.level === 'amber') parts.push('needs attention');
  if (attention.level === 'red') parts.push('not working');
  return parts.join(', ');
}

// --- Search ----------------------------------------------------------------------------------------------------

/** A search result: a section, or a row in it. */
export type SearchHit = { readonly section: Section; readonly row: SearchRow | null };

const words = (text: string) => text.toLocaleLowerCase('en-GB').split(/[^\p{L}\p{N}]+/u).filter(Boolean);

/**
 * Rows and sections whose title, help or other words hold every word typed, each as the start of a word ("pre-roll"
 * finds Before an event by its words; "ntf" finds ntfy). Only the sections the person sees are searched.
 * Titles that match come first, then help, in the sidebar's order. A row whose control needs a capability is offered
 * only when the server has it (`capabilities`).
 */
export function searchSettings(query: string, sections: readonly Section[], capabilities: readonly string[] = []): SearchHit[] {
  const typed = words(query);
  if (!typed.length) return [];
  const matches = (text: readonly string[]) => typed.every((word) => text.some((each) => each.startsWith(word)));
  const titled: SearchHit[] = [];
  const helped: SearchHit[] = [];
  for (const section of sections) {
    if (matches(words(section.label))) titled.push({ section, row: null });
    for (const row of section.rows) {
      if (row.capability && !capabilities.includes(row.capability)) continue;
      const title = words(row.title);
      if (matches(title)) titled.push({ section, row });
      else if (matches([...title, ...words(row.help ?? ''), ...(row.words ?? []).flatMap(words)])) helped.push({ section, row });
    }
  }
  return [...titled, ...helped];
}
