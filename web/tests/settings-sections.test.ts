// The Settings sections, who sees each, the sidebar's attention, and search.
import { describe, expect, it } from 'vitest';
import {
  attentionWords, NO_ATTENTION, searchSettings, sectionFor, SECTIONS, visibleSections, type Section,
} from '../src/ui/settings/sections';

const ids = (sections: readonly Section[]) => sections.map((section) => section.id);

describe('sections', () => {
  it('lists This server’s sections in the order people look for things, then This device', () => {
    expect(ids(visibleSections('admin'))).toEqual(['cameras', 'recording', 'detection', 'notifications', 'viewing', 'storage', 'people', 'server', 'device']);
  });

  it('a viewer sees only This device and Account', () => {
    expect(ids(visibleSections('viewer'))).toEqual(['device', 'account']);
  });

  it('reads the section from the address: none at /settings, hidden for a viewer following an admin’s link, unknown names as unknown', () => {
    expect(sectionFor([], 'admin')).toEqual({ kind: 'root' });
    expect(sectionFor(['recording'], 'admin')).toMatchObject({ kind: 'section', section: { id: 'recording' }, rest: [] });
    expect(sectionFor(['cameras', 'cam-1'], 'admin')).toMatchObject({ kind: 'section', section: { id: 'cameras' }, rest: ['cam-1'] });
    expect(sectionFor(['recording'], 'viewer')).toMatchObject({ kind: 'hidden', section: { id: 'recording' } });
    expect(sectionFor(['account'], 'admin')).toMatchObject({ kind: 'hidden' });
    expect(sectionFor(['devices', 'this'], 'admin')).toEqual({ kind: 'unknown' });
    expect(sectionFor(['device'], 'viewer')).toMatchObject({ kind: 'section', section: { id: 'device' } });
  });
});

describe('attention', () => {
  it('says a count and a dot in words', () => {
    expect(attentionWords({ count: 10, level: 'none' })).toBe('10');
    expect(attentionWords({ count: null, level: 'amber' })).toBe('needs attention');
    expect(attentionWords({ count: 3, level: 'red' })).toBe('3, not working');
    expect(attentionWords(NO_ATTENTION)).toBe('');
  });
});

describe('search', () => {
  const admin = visibleSections('admin');
  const detects = ['analysis.v1'];

  it('finds a row by its title, a word in its help or another word for it, each typed word as the start of a word', () => {
    expect(searchSettings('activity', admin, detects).map((hit) => hit.row?.id)).toEqual(['tile-activity']);
    // Viewing's tile switch outlines a tile too, and comes before This device in the sidebar.
    expect(searchSettings('outl', admin, detects).map((hit) => hit.row?.id)).toEqual(['plain-motion-tiles', 'tile-activity']);
    // Detection's row has them in its title, so it comes first; then what starts a recording by its help, and
    // Notifications' Rules, which has them as other words for it, and Viewing's plain motion, which says
    // them in its help, in the sidebar's order.
    expect(searchSettings('vehicle anim', admin, detects).map((hit) => hit.row?.id)).toEqual(['detect', 'records', 'rules', 'plain-motion', 'tile-activity', 'box-classes']);
    expect(searchSettings('ctivity', admin)).toEqual([]);
  });

  it('finds sections by name, titles before help', () => {
    const hits = searchSettings('camera', admin, detects);
    expect(hits[0]).toMatchObject({ section: { id: 'cameras' }, row: null });
    // Camera video, Recording's rows, Detection's and Viewing's tile switch: each "Cameras with their own … settings" by its title, the rest by help.
    expect(hits.map((hit) => hit.row?.id ?? hit.section.id)).toEqual(['cameras', 'remove', 'order', 'add', 'camera-video', 'own', 'own-detection', 'camera-text', 'tile-activity', 'camera-picture', 'show-camera-text', 'snapshot-camera-text', 'states', 'use-at-most', 'presets', 'now', 'rules', 'plain-motion-tiles', 'people', 'keys', 'readout', 'show-boxes']);
  });

  it('finds how a picture fills its space, for the grid and for a camera', () => {
    for (const words of ['whole', 'crop', 'fill']) {
      expect(searchSettings(words, admin).map((hit) => hit.row?.id), words).toEqual(expect.arrayContaining(['grid-picture', 'camera-picture']));
    }
  });

  it('finds Starts a recording', () => {
    for (const words of ['starts a recording', 'cat', 'plain motion record']) {
      expect(searchSettings(words, admin).map((hit) => hit.row?.id), words).toEqual(['records']);
    }
  });

  it('finds Recording’s rows by their other words', () => {
    expect(searchSettings('pre-roll', admin).map((hit) => hit.row?.id)).toEqual(['before-event']);
    expect(searchSettings('retention', admin).map((hit) => hit.row?.id)).toContain('keep-footage');
    expect(searchSettings('template', admin).map((hit) => hit.row?.id)).toEqual(['presets']);
  });

  it('finds Camera video by its title and by the words people use for a camera’s video settings', () => {
    for (const query of ['camera video', 'codec', 'bitrate', 'frame rate', 'h.265', 'ntp', 'key picture']) {
      expect([query, searchSettings(query, admin).map((hit) => hit.row?.id)]).toEqual([query, ['camera-video']]);
    }
    expect(searchSettings('codec', visibleSections('viewer'))).toEqual([]);
  });

  it('finds where notifications go by the kinds of receiver ("ntfy" finds Send to)', () => {
    expect(searchSettings('ntfy', admin).map((hit) => `${hit.section.id}/${hit.row?.id}`)).toEqual(['notifications/send-to']);
    expect(searchSettings('pushover', admin).map((hit) => `${hit.section.id}/${hit.row?.id}`)).toEqual(['notifications/send-to']);
    expect(searchSettings('webhook', admin).map((hit) => hit.row?.id)).toEqual(['send-to']);
    expect(searchSettings('send test', admin).map((hit) => hit.row?.id)).toEqual(['send-test']);
    expect(searchSettings('ntfy', visibleSections('viewer'))).toEqual([]);
    expect(searchSettings('pushover', visibleSections('viewer'))).toEqual([]);
  });

  it('finds Server’s, This device’s and Account’s rows', () => {
    const at = (query: string, sections = admin, capabilities: string[] = []) => searchSettings(query, sections, capabilities).map((hit) => `${hit.section.id}/${hit.row?.id ?? ''}`);
    expect(at('backup')).toEqual(['server/settings-file']);
    expect(at('import')).toEqual(['server/settings-file']);
    expect(at('restart')).toEqual(['server/health-recording']);
    expect(at('uptime')).toEqual(['server/running-for']);
    // Notifications' Rules says "times" and "zones" in its help, so it follows.
    expect(at('time zone')).toEqual(['server/time-zone', 'notifications/rules']);
    expect(at('data folder')).toEqual(['server/data-folder', 'storage/index']);
    expect(at('listen')).toEqual(['server/listen']);
    expect(at('fit all')).toEqual(['device/grid-layout']);
    expect(at('readout')).toEqual(['device/readout']);
    expect(at('sign out')).toContain('device/sign-out');
    // Boxes and a tile's activity need analysis.v1.
    for (const words of ['activity', 'outline']) expect(at(words), words).not.toContain('device/tile-activity');
    expect(at('live picture')).toEqual([]);
    expect(at('live picture', admin, ['analysis.v1'])).toEqual(['device/live-picture']);
    expect(at('boxes in snapshots', admin, ['analysis.v1'])).toEqual(['device/snapshot-boxes']);
    // A viewer finds This device and Account, never Server.
    const viewer = visibleSections('viewer');
    expect(at('backup', viewer)).toEqual([]);
    expect(at('what you can see', viewer)).toEqual(['account/what-you-can-see']);
    expect(at('your devices', viewer)).toEqual(['account/your-devices']);
    expect(at('time zone', viewer)).toEqual(['account/server-time-zone']);
  });

  it('finds the Viewing rows and the time format on Server', () => {
    const at = (query: string) => searchSettings(query, admin, detects).map((hit) => `${hit.section.id}/${hit.row?.id ?? ''}`);
    expect(at('grid tiles')).toEqual(['viewing/tile-boxes', 'viewing/plain-motion-tiles']);
    expect(at('labels when')).toEqual(['viewing/not-moving-labels']);
    expect(at('time format')).toEqual(['server/time-format']);
    expect(at('24')).toContain('server/time-format');
  });

  it('finds Viewing’s rows by their titles and words, and never for a viewer', () => {
    const at = (query: string) => searchSettings(query, admin).map((hit) => `${hit.section.id}/${hit.row?.id ?? ''}`);
    expect(at('parked')).toEqual(['viewing/not-moving', 'viewing/not-moving-labels']);
    expect(at('confidence')).toEqual(['viewing/labels']);
    expect(at('labels')).toEqual(['viewing/not-moving-labels', 'viewing/labels', 'viewing/tile-boxes']);
    expect(at('grid tiles')).toEqual(['viewing/tile-boxes', 'viewing/plain-motion-tiles']);
    // By title in the sidebar's order, then what starts a recording and Rules by their help.
    expect(at('motion')).toEqual(['detection/motion-notifies', 'viewing/plain-motion', 'viewing/plain-motion-tiles', 'detection/records', 'notifications/rules']);
    expect(searchSettings('parked', visibleSections('viewer'))).toEqual([]);
  });

  it('holds only the rows of sections the person may see', () => {
    const viewer = visibleSections('viewer');
    expect(searchSettings('remove', viewer)).toEqual([]);
    expect(searchSettings('remove', admin).map((hit) => hit.row?.id)).toEqual(['remove', 'people']);
    expect(searchSettings('people', viewer)).toEqual([]);
  });

  it('nothing typed finds nothing', () => {
    expect(searchSettings('  ', admin)).toEqual([]);
  });

  it('every row has an ID unique in its section, and every section is in the list once', () => {
    expect(new Set(SECTIONS.map((section) => section.id)).size).toBe(SECTIONS.length);
    for (const section of SECTIONS) expect(new Set(section.rows.map((row) => row.id)).size).toBe(section.rows.length);
  });

  it('offers Recording’s Full-size stills row only with stills.timed', () => {
    const at = (query: string, capabilities: string[]) => searchSettings(query, admin, capabilities).map((hit) => `${hit.section.id}/${hit.row?.id ?? ''}`);
    expect(at('full-size stills', [])).toEqual([]);
    expect(at('full-size stills', ['stills.timed'])).toContain('recording/timed-stills');
  });
});
