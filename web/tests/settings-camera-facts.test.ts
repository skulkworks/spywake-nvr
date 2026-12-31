// What Settings → Cameras says about a camera: tags from the API's fixture
// policies, how it records in the Record pop-up's words, the list's line, and the facts health gives.
import { describe, expect, it } from 'vitest';
import cameraAnalysis from '../../crates/sw-api/fixtures/camera-analysis.json';
import cameraPut from '../../crates/sw-api/fixtures/camera-put.json';
import healthItem from '../../crates/sw-api/fixtures/health.json';
import templateItem from '../../crates/sw-api/fixtures/template.json';
import type { Camera, Health } from '../src/lib/sw/api';
import {
  camerasCount, cameraNeighbours, cameraTags, cameraWebPage, effectiveValue, headerFacts, howItRecords, keyEveryText, listLineParts, problemLine, RECORD_CHOICES, recordChoice, streamLine,
} from '../src/ui/settings/camera-facts';

const camera = cameraPut as unknown as Camera;
const presets = new Map([[templateItem.id, templateItem.value]]);
const defaults = { main: [{ key: 'mode', value: 'continuous' }, { key: 'max_age_us', value: 0 }], sub: [{ key: 'mode', value: 'continuous' }] };
const health = healthItem.value as unknown as Health;

describe('tags from the fixture policies', () => {
  it('the fixture camera follows the fixture preset and keeps footage its own way: a preset tag and Own recording', () => {
    expect(cameraTags(camera, presets, undefined)).toEqual([
      { kind: 'preset', text: 'Incident main' },
      { kind: 'own-recording', text: 'Own recording' },
    ]);
  });

  it('an analysis override is Own detection; an empty one is not', () => {
    expect(cameraTags({ settings: { main: [], sub: [] } }, presets, cameraAnalysis.value)).toEqual([{ kind: 'own-detection', text: 'Own detection' }]);
    expect(cameraTags({ settings: { main: [], sub: [] } }, presets, {})).toEqual([]);
  });

  it('camera video values are not Own recording, and a preset this page doesn’t know has no tag', () => {
    expect(cameraTags({ template_id: 'unknown', settings: { main: [{ key: 'codec', value: 'hevc' }], sub: [] } }, presets, undefined)).toEqual([]);
  });
});

describe('how a camera records', () => {
  it('has words for all nine combinations, the five people use first, each once', () => {
    expect(RECORD_CHOICES).toHaveLength(9);
    expect(RECORD_CHOICES.filter((choice) => choice.common).map((choice) => choice.label)).toEqual([
      'Main and sub all the time', 'Sub all the time, main around events', 'Both around events', 'Sub all the time, no main', 'Don’t record: live only',
    ]);
    expect(new Set(RECORD_CHOICES.map((choice) => `${choice.main}/${choice.sub}`)).size).toBe(9);
    expect(recordChoice('incidents', 'continuous')?.label).toBe('Sub all the time, main around events');
    expect(recordChoice('off', 'incidents')?.label).toBe('Sub around events, no main');
    expect(recordChoice(undefined, 'off')).toBeUndefined();
  });

  it('resolves each stream’s mode: the camera’s own, else its preset’s, else the defaults', () => {
    // The fixture preset records main around events; the defaults record sub all the time.
    expect(effectiveValue('main', 'mode', camera, templateItem.value, defaults)).toEqual({ value: 'incidents', source: { kind: 'preset', id: templateItem.id } });
    expect(effectiveValue('main', 'max_age_us', camera, templateItem.value, defaults)?.source).toEqual({ kind: 'own' });
    expect(howItRecords(camera, templateItem.value, defaults)).toBe('Sub all the time, main around events');
    expect(howItRecords({ settings: { main: [], sub: [] } }, undefined, defaults)).toBe('Main and sub all the time');
  });

  it('the list’s line: recording or not while it’s meant to, then how; a Disabled camera says what that means', () => {
    expect(listLineParts('active', true, 'Main and sub all the time')).toEqual(['recording', 'Main and sub all the time']);
    expect(listLineParts('hidden', false, 'Both around events')).toEqual(['not recording', 'Both around events']);
    expect(listLineParts('active', false, 'Don’t record: live only')).toEqual(['Don’t record: live only']);
    expect(listLineParts('active', null, null)).toEqual([]);
    expect(listLineParts('disabled', false, 'Both around events')).toEqual(['Not recording or detecting. Its past events stay in Events.']);
  });
});

describe('what health says', () => {
  it('the header’s facts and a stream row’s line', () => {
    expect(headerFacts(health)).toBe('H.264 1920×1080 at 20 fps, sub 640×360');
    expect(streamLine(health.streams.main)).toBe('Live · H.264 · 1920×1080 · 20 fps · 4 Mbit/s · a key picture every 5 s');
    expect(streamLine(undefined)).toBe('No state yet');
  });

  it('a key picture under two seconds apart keeps its tenths, so Connection and Camera video say the same', () => {
    expect(keyEveryText(500_000)).toBe('every 0.5 s');
    expect(keyEveryText(1_900_000)).toBe('every 1.9 s');
    expect(keyEveryText(2_400_000)).toBe('every 2 s');
    // An all-intra 25 fps stream (40 ms) never reads "every 0 s".
    expect(keyEveryText(40_000)).toBe('every 40 ms');
    expect(keyEveryText(99_000)).toBe('every 99 ms');
    expect(keyEveryText(100_000)).toBe('every 0.1 s');
    expect(streamLine({ ...health.streams.main, probe: { ...health.streams.main.probe, median_key_interval_us: 40_000 } }))
      .toMatch(/a key picture every 40 ms$/);
    expect(streamLine({ ...health.streams.main, probe: { ...health.streams.main.probe, median_key_interval_us: 500_000 } }))
      .toMatch(/a key picture every 0\.5 s$/);
  });

  it('a problem gets its own line; a live camera, a Disabled one or one with no health has none', () => {
    const down = { state: 'offline', since_us: 1_800_000_000_000_000, last_picture_us: 1_799_999_000_000_000 } as const;
    const offline: Health = { ...health, streams: { main: { ...health.streams.main, ...down }, sub: { ...health.streams.sub, ...down } } };
    expect(problemLine('active', offline, 1_800_000_060_000, 'UTC')).toMatch(/picture/i);
    expect(problemLine('active', health, 1_800_000_000_000, 'UTC')).toBeNull();
    expect(problemLine('disabled', offline, 1_800_000_060_000, 'UTC')).toBeNull();
    expect(problemLine('active', undefined, 0, 'UTC')).toBeNull();
  });

  it('counts cameras in words', () => {
    expect(camerasCount(0)).toBe('No cameras');
    expect(camerasCount(1)).toBe('One camera');
    expect(camerasCount(10)).toBe('Ten cameras');
    expect(camerasCount(12)).toBe('12 cameras');
  });
});

describe('camera web page address', () => {
  it('needs an explicit host after ://', () => {
    for (const url of ['https:///onvif/device_service', 'https:onvif/device_service', 'http:/192.0.2.31/']) {
      expect(cameraWebPage({ management: { driver: 'onvif', url }, endpoints: { main: null, sub: null } }), url).toBeNull();
    }
    expect(cameraWebPage({ management: null, endpoints: { main: 'rtsp:///cam/realmonitor', sub: 'rtsp://192.0.2.40:554/sub' } }))
      .toBe('http://192.0.2.40/');
  });

  it('uses the management address with scheme, host and port only, stripping path, query and fragment', () => {
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'http://192.0.2.31:8080/onvif/device_service?channel=1#top' },
      endpoints: { main: 'rtsp://192.0.2.99:554/stream1', sub: null },
    })).toBe('http://192.0.2.31:8080/');
    expect(cameraWebPage({
      management: { driver: 'dahua', url: 'https://192.0.2.31:8443/cgi-bin/configManager.cgi' },
      endpoints: { main: null, sub: null },
    })).toBe('https://192.0.2.31:8443/');
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'http://192.0.2.31/onvif/device_service' },
      endpoints: { main: null, sub: null },
    })).toBe('http://192.0.2.31/');
  });

  it('never keeps user info from a management address', () => {
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'http://admin:secret@192.0.2.31:8080/onvif/device_service' },
      endpoints: { main: null, sub: null },
    })).toBe('http://192.0.2.31:8080/');
    expect(cameraWebPage({
      management: { driver: 'dahua', url: 'https://owner@192.0.2.31/admin' },
      endpoints: { main: null, sub: null },
    })).toBe('https://192.0.2.31/');
  });

  it('falls back to the main stream host (else sub) as http://<host>/ without the RTSP port or user info', () => {
    expect(cameraWebPage({
      management: null,
      endpoints: { main: 'rtsp://user:pass@192.0.2.31:554/cam/realmonitor?channel=1&subtype=0', sub: 'rtsp://192.0.2.42:554/sub' },
    })).toBe('http://192.0.2.31/');
    expect(cameraWebPage({
      management: null,
      endpoints: { main: null, sub: 'rtsp://user:pass@192.0.2.42:8554/sub' },
    })).toBe('http://192.0.2.42/');
  });

  it('keeps IPv6 hosts in brackets for management and stream addresses', () => {
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'https://[2001:db8::1]:8443/onvif/device_service' },
      endpoints: { main: null, sub: null },
    })).toBe('https://[2001:db8::1]:8443/');
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'http://[2001:db8::1]/onvif' },
      endpoints: { main: null, sub: null },
    })).toBe('http://[2001:db8::1]/');
    expect(cameraWebPage({
      management: null,
      endpoints: { main: 'rtsp://user:pass@[2001:db8::1]:554/stream1', sub: null },
    })).toBe('http://[2001:db8::1]/');
    expect(cameraWebPage({
      management: null,
      endpoints: { main: null, sub: 'rtsp://[::1]:8554/sub' },
    })).toBe('http://[::1]/');
  });

  it('returns null when nothing is set', () => {
    expect(cameraWebPage(null)).toBeNull();
    expect(cameraWebPage(undefined)).toBeNull();
    expect(cameraWebPage({ management: null, endpoints: { main: null, sub: null } })).toBeNull();
    expect(cameraWebPage({ management: null, endpoints: { main: '', sub: '   ' } })).toBeNull();
  });

  it('returns null for a non-http management scheme or invalid address', () => {
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'ftp://192.0.2.31/onvif' },
      endpoints: { main: null, sub: null },
    })).toBeNull();
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'javascript:alert(1)' },
      endpoints: { main: 'rtsp://192.0.2.31:554/stream1', sub: null },
    })).toBeNull();
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'rtsp://192.0.2.31:554/stream1' },
      endpoints: { main: null, sub: null },
    })).toBeNull();
    expect(cameraWebPage({
      management: { driver: 'onvif', url: 'not a url' },
      endpoints: { main: null, sub: null },
    })).toBeNull();
    expect(cameraWebPage({
      management: null,
      endpoints: { main: 'javascript:alert(1)', sub: 'ftp://192.0.2.31/stream' },
    })).toBeNull();
  });
});

describe('previous and next camera', () => {
  const list = [
    { id: 'c1', name: 'Garage' },
    { id: 'c2', name: 'Front porch' },
    { id: 'c3', name: 'Path' },
  ];

  it('picks the neighbours around a middle camera', () => {
    expect(cameraNeighbours(list, 'c2')).toEqual({
      prev: { id: 'c1', name: 'Garage' },
      next: { id: 'c3', name: 'Path' },
    });
  });

  it('wraps from the first camera back to the last', () => {
    expect(cameraNeighbours(list, 'c1')).toEqual({
      prev: { id: 'c3', name: 'Path' },
      next: { id: 'c2', name: 'Front porch' },
    });
  });

  it('wraps from the last camera forward to the first', () => {
    expect(cameraNeighbours(list, 'c3')).toEqual({
      prev: { id: 'c2', name: 'Front porch' },
      next: { id: 'c1', name: 'Garage' },
    });
  });

  it('returns null with one camera', () => {
    expect(cameraNeighbours([{ id: 'c1', name: 'Garage' }], 'c1')).toBeNull();
  });

  it('returns null when the camera is missing from the list', () => {
    expect(cameraNeighbours(list, 'missing')).toBeNull();
  });
});
