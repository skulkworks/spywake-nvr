// The camera view's note on why it shows the stream it shows: stepped down to sub because
// pictures fell behind, Slow because they fall behind with no sub stream to step down to, or a stream this browser
// cannot play. Its words, and the choice of stream the owner keeps for a camera on this device ("Use the sub stream"),
// as plain TypeScript, tested without a browser.
import type { Profile } from '../lib/sw/api';
import type { StreamNote, UnplayableStream } from '../lib/sw/live-engine';
import { streamLabel } from './camera-screen';
import type { TileState } from './tile-state';

/**
 * A stream the owner chose to keep from a note: `remembered` for this camera on this device (Use the sub stream), or
 * for this view only (Keep SD or Keep HD). Its chip opens a note that lets it go.
 */
export type KeptNote = { readonly kind: 'kept'; readonly profile: Profile; readonly remembered: boolean };

/** A note the stream chip shows: every kind but `unplayable`, which the camera view says in place of a picture. */
export type ChipNote = Exclude<StreamNote, { readonly kind: 'unplayable' }>;

/** What a note's control does. */
export type NoteAction = 'try-main' | 'keep-sub' | 'use-other' | 'forget';

export type StreamNoteWords = {
  /** The stream chip's words while the note holds ("Slow"), or null to keep its usual label (SD, HD, 4K). */
  readonly chip: string | null;
  /** The chip's tooltip and accessible name. */
  readonly title: string;
  /** The note. */
  readonly text: string;
  /**
   * The note's controls: `try-main` (Try 4K again), `keep-sub` (Keep SD or Keep HD), `use-other` (Use the sub stream) and
   * `forget` (back to the usual choice from a stream kept on this device).
   */
  readonly actions: readonly { readonly action: NoteAction; readonly label: string }[];
  /** What "Why?" opens, for a stream this browser cannot play; null for the others. */
  readonly why: string | null;
  /** The note shows without a tap: a stream that cannot be played here. The others open from the chip. */
  readonly open: boolean;
  /** The chip turns amber: the view shows a stream it would not choose. A kept stream's chip stays as it was. */
  readonly amber: boolean;
};

/** A codec's name as people know it: AVC and HEVC, or the name health gives in capitals. */
export function codecName(codec: string): string {
  const name = codec.toLowerCase();
  if (name === 'avc' || name === 'h264' || name === 'h.264') return 'AVC';
  if (name === 'hevc' || name === 'h265' || name === 'h.265') return 'HEVC';
  return codec.toUpperCase();
}

/** The stream menu without a note: the two streams to choose from by the chip's own words, and which one shows. The apps have the same (`StreamNote`). */
export const streamChoices = (mainLabel: string, subLabel: string) => ({ main: `Auto (${mainLabel})`, sub: `Sub (${subLabel})` });
export const streamShown = (profile: Profile, label: string) => `Showing the ${profile} stream (${label}).`;

type Size = { width?: number | null; height?: number | null };

/** "4K", "HD" or "SD" for a stream's size, or its name ("main") when health gives no size. */
function streamName(profile: Profile, size: Size | undefined): string {
  return (size?.width && size.height ? streamLabel(size.width, size.height) : null) ?? profile;
}

/**
 * The note's words. `name` is the camera's name; `mainSize` is its main stream's size as health gives it, so the note
 * names it as the picture would ("The 4K stream"), or "The main stream" without one. `subSize`, the sub stream's, names
 * the button keeping it as the chip names that stream: Keep HD from 1280×720, Keep SD below it or with no size.
 */
export function streamNoteWords(note: ChipNote | KeptNote, name: string, mainSize?: Size, subSize?: Size): StreamNoteWords {
  if (note.kind === 'kept') {
    const other: Profile = note.profile === 'sub' ? 'main' : 'sub';
    const main = streamName('main', mainSize);
    if (note.remembered) {
      return {
        chip: null, title: `Kept on the ${note.profile} stream on this device`,
        text: `This device keeps ${name || 'this camera'} on its ${note.profile} stream, as chosen when its ${other} stream couldn’t play here.`,
        actions: [{ action: 'forget', label: `Try the ${other} stream` }], why: null, open: false, amber: false,
      };
    }
    return {
      chip: null, title: `Kept on the ${note.profile} stream for this view`,
      text: `Kept on the ${note.profile} stream for this view.`,
      actions: [{ action: 'try-main', label: main === 'main' ? 'Try main again' : `Try ${main} again` }], why: null, open: false, amber: false,
    };
  }
  if (note.kind === 'stepped-down') {
    const main = streamName('main', mainSize);
    return {
      chip: null,
      title: `Showing the sub stream: the ${main} stream fell behind`,
      text: note.latePercent === null
        ? `Showing the sub stream. The ${main} stream stopped sending pictures on this connection.`
        : `Showing the sub stream. The ${main} stream fell behind on this connection (${note.latePercent}% of pictures late).`,
      actions: [
        { action: 'try-main', label: main === 'main' ? 'Try main again' : `Try ${main} again` },
        { action: 'keep-sub', label: ['4K', 'HD'].includes(streamName('sub', subSize)) ? 'Keep HD' : 'Keep SD' },
      ],
      why: null,
      open: false,
      amber: true,
    };
  }
  if (note.kind !== 'codec') {
    return {
      chip: 'Slow',
      title: 'Pictures are falling behind',
      text: `${note.latePercent === null ? 'The main stream stopped sending pictures on this connection.' : `Pictures are falling behind on this connection (${note.latePercent}% late).`} This camera has no sub stream to step down to, so the view stays on its main stream.`,
      actions: [],
      why: null,
      open: false,
      amber: true,
    };
  }
  const codec = codecName(note.codec);
  const size = note.width && note.height ? ` ${note.width}×${note.height}` : '';
  const other = note.otherCodec ? `Its ${note.other} stream is ${codecName(note.otherCodec)} and plays here.` : `Its ${note.other} stream plays here.`;
  const softer = note.other === 'sub' ? ', with fewer pixels, so the picture is softer when zoomed' : '';
  if (note.cause === 'setup') {
    // The codec check said yes and the decoder then could not be set up for the stream.
    return {
      chip: null,
      title: `This browser can’t set up a decoder for the ${note.stream} stream`,
      text: `This browser couldn’t set up a decoder for ${name || 'this camera'}’s ${note.stream} stream (${codec}${size}). ${other}`,
      actions: [{ action: 'use-other', label: `Use the ${note.other} stream` }],
      why: `This browser says it plays ${codec}, but it couldn’t set up a decoder for this stream, often for a size or profile beyond what this computer decodes. The ${note.other} stream is on screen instead${softer}. Another browser, or the camera set to send a smaller size or another codec on its ${note.stream} stream, may play it in full.`,
      open: true,
      amber: true,
    };
  }
  if (note.cause === 'decoder') {
    // The codec check said yes and the decoder then failed on the stream's first key picture.
    return {
      chip: null,
      title: `This browser can’t decode the ${note.stream} stream`,
      text: `This browser can’t decode ${name || 'this camera'}’s ${note.stream} stream (${codec}${size}): its decoder failed on the first picture. ${other}`,
      actions: [{ action: 'use-other', label: `Use the ${note.other} stream` }],
      why: `This browser says it plays ${codec}, but its decoder failed on the first picture of this stream, often for a size or profile beyond what this computer decodes. The ${note.other} stream is on screen instead${softer}. Another browser, or the camera set to send a smaller size or another codec on its ${note.stream} stream, may play it in full.`,
      open: true,
      amber: true,
    };
  }
  return {
    chip: null,
    title: `This browser can’t play ${codec}`,
    text: `This browser can’t play ${codec}. ${name || 'This camera'}’s ${note.stream} stream is ${codec}${size}. ${other}`,
    actions: [{ action: 'use-other', label: `Use the ${note.other} stream` }],
    why: `A browser plays only the codecs this computer decodes for it, and ${codec} is often among the missing. The ${note.other} stream is on screen instead${softer}. Another browser, or the camera set to send ${note.otherCodec ? codecName(note.otherCodec) : 'another codec'} on its ${note.stream} stream, plays it in full.`,
    open: true,
    amber: true,
  };
}

/** What the camera view and its tile say when neither of a camera's streams can be played in this browser. */
export type UnplayableWords = {
  /** The state chip ("Can’t play"). */
  readonly chip: string;
  /** Over the camera view's picture area. */
  readonly headline: string;
  /** Under it: each stream with its codec and size and why it cannot be played. */
  readonly detail: string;
  /** The tile's sentence, short ("This browser can’t play its streams"), and its codecs (" · HEVC, AVC"). */
  readonly short: string;
  readonly codecs: string;
};

/**
 * The words for a camera neither of whose streams plays in this browser: one whose codec the
 * browser does not decode, one whose decoder failed on its first picture, or one turned off or offline,
 * never both off or offline.
 */
export function unplayableWords(streams: readonly UnplayableStream[]): UnplayableWords {
  // Not playable here (its codec, or its decoder), and not playable for now anywhere (turned off, or offline).
  const blocked = streams.filter((stream) => stream.cause !== 'off' && stream.cause !== 'offline');
  const away = blocked.length === 1 ? streams.find((stream) => stream !== blocked[0]) : undefined;
  const headline = away?.cause === 'offline'
    ? `The ${away.stream} stream is offline, and this browser can’t play the ${blocked[0].stream} stream`
    : away ? `This browser can’t play this camera’s ${blocked[0].stream} stream`
    : 'This browser can’t play either of this camera’s streams';
  const sentence = (stream: UnplayableStream) => {
    const name = stream.stream === 'main' ? 'Main stream' : 'Sub stream';
    if (stream.cause === 'off') return `${name}: turned off.`;
    const what = [stream.codec ? codecName(stream.codec) : null, stream.width && stream.height ? `${stream.width}×${stream.height}` : null]
      .filter(Boolean).join(' ');
    const why = stream.cause === 'offline' ? 'offline'
      : stream.cause === 'browser' ? 'a codec this browser doesn’t play'
      : stream.cause === 'setup' ? 'this browser couldn’t set up a decoder for it'
      : 'this browser’s decoder failed on its first picture';
    return `${name}${what ? `: ${what},` : ':'} ${why}.`;
  };
  const codecs = [...new Set(blocked.map((stream) => stream.codec && codecName(stream.codec)).filter((codec): codec is string => !!codec))];
  return {
    chip: 'Can’t play',
    headline,
    detail: streams.map(sentence).join(' '),
    short: away?.cause === 'offline'
      ? `${away.stream === 'main' ? 'Main' : 'Sub'} stream offline; this browser can’t play the ${blocked[0].stream} stream`
      : away ? `This browser can’t play its ${blocked[0].stream} stream` : 'This browser can’t play its streams',
    codecs: codecs.length ? ` · ${codecs.join(', ')}` : '',
  };
}

/** A tile for a camera neither of whose streams plays here: a steady failure, with no first-load sheen. */
export function unplayableTile(words: UnplayableWords): TileState {
  return {
    tone: 'bad', pulse: false, chip: words.chip, detail: words.short, more: words.codecs || null,
    spoken: `${words.chip}. ${words.headline}${words.codecs ? ` (${words.codecs.slice(3)})` : ''}`, changesAt: null, awaitsPicture: false,
  };
}

/** Where a camera's kept stream is stored on this device: per server and camera. */
export function streamPinKey(installationId: string, cameraId: string): string {
  return `sw.stream-pin.${installationId}.${cameraId}`;
}

type Storage = Pick<globalThis.Storage, 'getItem' | 'setItem' | 'removeItem'>;

/** The stream the owner chose to keep for this camera on this device, or null for the usual choice. */
export function readStreamPin(storage: () => Storage | undefined, installationId: string, cameraId: string): Profile | null {
  try {
    const value = storage()?.getItem(streamPinKey(installationId, cameraId));
    return value === 'main' || value === 'sub' ? value : null;
  } catch {
    return null;
  }
}

/** Keeps `profile` for this camera on this device, or forgets the choice with null. A storage that refuses is ignored. */
export function writeStreamPin(storage: () => Storage | undefined, installationId: string, cameraId: string, profile: Profile | null) {
  try {
    const store = storage();
    if (!store) return;
    if (profile) store.setItem(streamPinKey(installationId, cameraId), profile);
    else store.removeItem(streamPinKey(installationId, cameraId));
  } catch {
    // Private browsing with storage refused: the choice holds for this view only.
  }
}
