import { describe, expect, it } from 'vitest';
import { codecName, readStreamPin, streamNoteWords, streamPinKey, unplayableTile, unplayableWords, writeStreamPin } from '../src/ui/stream-note';

class Memory {
  items = new Map<string, string>();
  getItem(key: string) { return this.items.get(key) ?? null; }
  setItem(key: string, value: string) { this.items.set(key, value); }
  removeItem(key: string) { this.items.delete(key); }
}

describe('the camera view says why it shows the stream it shows', () => {
  it('stepped down to sub: the design’s words, with how many pictures were late, Try 4K again and Keep SD', () => {
    const words = streamNoteWords({ kind: 'stepped-down', latePercent: 14 }, 'Barn', { width: 3840, height: 2160 });
    expect(words.text).toBe('Showing the sub stream. The 4K stream fell behind on this connection (14% of pictures late).');
    expect(words.actions.map((a) => a.label)).toEqual(['Try 4K again', 'Keep SD']);
    expect(words.actions.map((a) => a.action)).toEqual(['try-main', 'keep-sub']);
    expect(words.chip).toBeNull();
    expect(words.open).toBe(false);
  });

  it('the button keeping the sub stream names its size as the chip does: Keep HD from 1280 on the long side or 720 on the short, Keep SD below or with no size', () => {
    const keep = (sub?: { width?: number | null; height?: number | null }) =>
      streamNoteWords({ kind: 'stepped-down', latePercent: 14 }, 'Barn', { width: 3840, height: 2160 }, sub).actions.find((a) => a.action === 'keep-sub')?.label;
    expect(keep({ width: 1280, height: 720 })).toBe('Keep HD');
    expect(keep({ width: 1920, height: 1080 })).toBe('Keep HD');
    expect(keep({ width: 720, height: 1280 })).toBe('Keep HD');
    expect(keep({ width: 640, height: 360 })).toBe('Keep SD');
    expect(keep({ width: 1024, height: 576 })).toBe('Keep SD');
    // One dimension at the bound is enough, as for the chip's HD.
    expect(keep({ width: 1280, height: 540 })).toBe('Keep HD');
    expect(keep({ width: 1279, height: 540 })).toBe('Keep SD');
    expect(keep({ width: 960, height: 720 })).toBe('Keep HD');
    expect(keep({ width: 960, height: 719 })).toBe('Keep SD');
    expect(keep(undefined)).toBe('Keep SD');
    expect(keep({ width: null, height: null })).toBe('Keep SD');
  });

  it('stepped down from a stream of unknown size: it is the main stream', () => {
    const words = streamNoteWords({ kind: 'stepped-down', latePercent: 30 }, 'Barn', undefined);
    expect(words.text).toBe('Showing the sub stream. The main stream fell behind on this connection (30% of pictures late).');
    expect(words.actions[0].label).toBe('Try main again');
  });

  it('with no picture measured: says the stream stopped sending pictures on this connection, not a share', () => {
    expect(streamNoteWords({ kind: 'stepped-down', latePercent: null }, 'Barn', { width: 3840, height: 2160 }).text)
      .toBe('Showing the sub stream. The 4K stream stopped sending pictures on this connection.');
    expect(streamNoteWords({ kind: 'slow', latePercent: null }, 'Barn').text)
      .toBe('The main stream stopped sending pictures on this connection. This camera has no sub stream to step down to, so the view stays on its main stream.');
  });

  it('with no sub stream to step down to: the chip says Slow, and the note why', () => {
    const words = streamNoteWords({ kind: 'slow', latePercent: 22 }, 'Barn');
    expect(words.chip).toBe('Slow');
    expect(words.text).toBe('Pictures are falling behind on this connection (22% late). This camera has no sub stream to step down to, so the view stays on its main stream.');
    expect(words.actions).toEqual([]);
  });

  it('a stream this browser cannot play: which stream, its codec and size, that the other plays here, Use the sub stream and Why?', () => {
    const words = streamNoteWords({ kind: 'codec', stream: 'main', codec: 'hevc', width: 3840, height: 2160, other: 'sub', otherCodec: 'avc', cause: 'browser' }, 'Barn');
    expect(words.text).toBe('This browser can’t play HEVC. Barn’s main stream is HEVC 3840×2160. Its sub stream is AVC and plays here.');
    expect(words.actions).toEqual([{ action: 'use-other', label: 'Use the sub stream' }]);
    expect(words.why).toMatch(/^A browser plays only the codecs this computer decodes for it/);
    expect(words.open).toBe(true);
  });

  it('a stream of unknown size and an other stream of unknown codec still read plainly', () => {
    const words = streamNoteWords({ kind: 'codec', stream: 'main', codec: 'hevc', width: null, height: null, other: 'sub', otherCodec: null, cause: 'browser' }, '');
    expect(words.text).toBe('This browser can’t play HEVC. This camera’s main stream is HEVC. Its sub stream plays here.');
  });

  it('a stream kept on this device, or for this view, opens a note that lets it go; its chip is not amber', () => {
    const device = streamNoteWords({ kind: 'kept', profile: 'sub', remembered: true }, 'Barn', { width: 3840, height: 2160 });
    expect(device.text).toBe('This device keeps Barn on its sub stream, as chosen when its main stream couldn’t play here.');
    expect(device.actions).toEqual([{ action: 'forget', label: 'Try the main stream' }]);
    expect(device.amber).toBe(false);
    const view = streamNoteWords({ kind: 'kept', profile: 'sub', remembered: false }, 'Barn', { width: 3840, height: 2160 });
    expect(view.text).toBe('Kept on the sub stream for this view.');
    expect(view.actions).toEqual([{ action: 'try-main', label: 'Try 4K again' }]);
    expect(streamNoteWords({ kind: 'slow', latePercent: 5 }, 'Barn').amber).toBe(true);
  });

  it('a stream whose decoder failed on its first key: says so, with its codec and size, Use the sub stream and Why?', () => {
    const words = streamNoteWords({ kind: 'codec', stream: 'main', codec: 'hevc', width: 3840, height: 2160, other: 'sub', otherCodec: 'avc', cause: 'decoder' }, 'Barn');
    expect(words.title).toBe('This browser can’t decode the main stream');
    expect(words.text).toBe('This browser can’t decode Barn’s main stream (HEVC 3840×2160): its decoder failed on the first picture. Its sub stream is AVC and plays here.');
    expect(words.actions).toEqual([{ action: 'use-other', label: 'Use the sub stream' }]);
    expect(words.why).toMatch(/^This browser says it plays HEVC, but its decoder failed on the first picture of this stream/);
    expect(words).toMatchObject({ open: true, amber: true });
  });

  it('neither stream plays here: the camera view’s headline and each stream’s codec, size and why; the tile a steady failure', () => {
    const both = unplayableWords([
      { stream: 'main', codec: 'hevc', width: 3840, height: 2160, cause: 'browser' },
      { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'decoder' },
    ]);
    expect(both).toEqual({
      chip: 'Can’t play', headline: 'This browser can’t play either of this camera’s streams',
      detail: 'Main stream: HEVC 3840×2160, a codec this browser doesn’t play. Sub stream: AVC 640×360, this browser’s decoder failed on its first picture.',
      short: 'This browser can’t play its streams', codecs: ' · HEVC, AVC',
    });
    expect(unplayableTile(both)).toEqual({
      tone: 'bad', pulse: false, chip: 'Can’t play', detail: 'This browser can’t play its streams', more: ' · HEVC, AVC',
      spoken: 'Can’t play. This browser can’t play either of this camera’s streams (HEVC, AVC)', changesAt: null, awaitsPicture: false,
    });
    const off = unplayableWords([
      { stream: 'main', codec: 'hevc', width: null, height: null, cause: 'browser' },
      { stream: 'sub', codec: null, width: null, height: null, cause: 'off' },
    ]);
    expect(off).toMatchObject({ headline: 'This browser can’t play this camera’s main stream',
      detail: 'Main stream: HEVC, a codec this browser doesn’t play. Sub stream: turned off.', short: 'This browser can’t play its main stream', codecs: ' · HEVC' });
  });

  it('a decoder that could not be set up says so, apart from one that failed on the first picture', () => {
    const words = streamNoteWords({ kind: 'codec', cause: 'setup', stream: 'main', codec: 'avc', width: 3840, height: 2160, other: 'sub', otherCodec: 'avc' }, 'Barn');
    expect(words.title).toBe('This browser can’t set up a decoder for the main stream');
    expect(words.text).toBe('This browser couldn’t set up a decoder for Barn’s main stream (AVC 3840×2160). Its sub stream is AVC and plays here.');
    expect(words.why).toMatch(/^This browser says it plays AVC, but it couldn’t set up a decoder for this stream/);
    expect(words.actions).toEqual([{ action: 'use-other', label: 'Use the sub stream' }]);
    expect(unplayableWords([
      { stream: 'main', codec: 'avc', width: 3840, height: 2160, cause: 'setup' },
      { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'decoder' },
    ]).detail).toBe('Main stream: AVC 3840×2160, this browser couldn’t set up a decoder for it. Sub stream: AVC 640×360, this browser’s decoder failed on its first picture.');
  });

  it('one stream offline and the other not playable here: says each, the offline one as offline', () => {
    const mainOffline = unplayableWords([
      { stream: 'main', codec: 'avc', width: 3840, height: 2160, cause: 'offline' },
      { stream: 'sub', codec: 'hevc', width: 640, height: 360, cause: 'browser' },
    ]);
    expect(mainOffline).toEqual({
      chip: 'Can’t play', headline: 'The main stream is offline, and this browser can’t play the sub stream',
      detail: 'Main stream: AVC 3840×2160, offline. Sub stream: HEVC 640×360, a codec this browser doesn’t play.',
      short: 'Main stream offline; this browser can’t play the sub stream', codecs: ' · HEVC',
    });
    expect(unplayableWords([
      { stream: 'main', codec: 'avc', width: 2, height: 2, cause: 'decoder' },
      { stream: 'sub', codec: 'avc', width: 640, height: 360, cause: 'offline' },
    ])).toMatchObject({ headline: 'The sub stream is offline, and this browser can’t play the main stream',
      detail: 'Main stream: AVC 2×2, this browser’s decoder failed on its first picture. Sub stream: AVC 640×360, offline.',
      short: 'Sub stream offline; this browser can’t play the main stream', codecs: ' · AVC' });
  });

  it('codecs by the names people know', () => {
    expect([codecName('avc'), codecName('hevc'), codecName('H265'), codecName('mjpeg')]).toEqual(['AVC', 'HEVC', 'HEVC', 'MJPEG']);
  });
});

describe('the stream kept for a camera on this device', () => {
  it('is kept per server and camera, read back, and forgotten', () => {
    const memory = new Memory();
    expect(readStreamPin(() => memory, 'server-a', 'cam-1')).toBeNull();
    writeStreamPin(() => memory, 'server-a', 'cam-1', 'sub');
    expect(memory.items.get(streamPinKey('server-a', 'cam-1'))).toBe('sub');
    expect(readStreamPin(() => memory, 'server-a', 'cam-1')).toBe('sub');
    expect(readStreamPin(() => memory, 'server-a', 'cam-2')).toBeNull();
    expect(readStreamPin(() => memory, 'server-b', 'cam-1')).toBeNull();
    writeStreamPin(() => memory, 'server-a', 'cam-1', null);
    expect(readStreamPin(() => memory, 'server-a', 'cam-1')).toBeNull();
  });

  it('reads a stored value it does not know, or a storage that throws, as no choice', () => {
    const memory = new Memory();
    memory.setItem(streamPinKey('s', 'c'), 'best');
    expect(readStreamPin(() => memory, 's', 'c')).toBeNull();
    const broken = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); }, removeItem() { throw new Error('denied'); } };
    expect(readStreamPin(() => broken, 's', 'c')).toBeNull();
    expect(() => writeStreamPin(() => broken, 's', 'c', 'sub')).not.toThrow();
  });
});
