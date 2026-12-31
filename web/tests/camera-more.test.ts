import { describe, expect, it } from 'vitest';
import { moreItems, type MoreMenu } from '../src/ui/camera-more';

const nothing: MoreMenu = {
  stream: null, boxes: null, areaSearch: null, snapshot: null, speed: null, similar: null, step: null, resetZoom: null, previousCamera: null, nextCamera: null, settingsHref: null,
  copySettingsLink: null, performance: null, fullScreen: null, back: null, keys: () => {},
};
const run = () => {};
const all: MoreMenu = {
  stream: { label: '4K', note: null, amber: false, open: run }, boxes: { on: true, open: run }, areaSearch: { on: false, toggle: run }, snapshot: run, speed: { label: '1×', open: run }, similar: { off: null, run }, step: run, resetZoom: run, previousCamera: run, nextCamera: run,
  settingsHref: '/settings/cameras/a', copySettingsLink: run, performance: { on: false, toggle: run }, fullScreen: { on: false, toggle: run }, back: run, keys: run,
};

describe('the camera’s ⋯ menu', () => {
  it('has the Mac app’s entries, words and order, then Keyboard shortcuts', () => {
    expect(moreItems(all).map((item) => item.label)).toEqual([
      'Stream · 4K', 'Boxes', 'Search an area', 'Snapshot', 'Speed · 1×', 'Find similar', 'Previous frame', 'Next frame', 'Reset zoom', 'Previous camera', 'Next camera', 'Camera settings',
      'Copy camera settings link', 'Performance figures', 'Full screen', 'Back', 'Keyboard shortcuts',
    ]);
  });

  it('leaves out what does nothing here', () => {
    expect(moreItems(nothing).map((item) => item.label)).toEqual(['Keyboard shortcuts']);
  });

  it('says On or Off for boxes, and neither for a camera without detection', () => {
    const hint = (on: boolean | null) => moreItems({ ...all, boxes: { on, open: run } }).find((item) => item.id === 'boxes')!.hint;
    expect([hint(true), hint(false), hint(null)]).toEqual(['On', 'Off', undefined]);
  });

  it('says that full screen is left when it is on (26 December 2026)', () => {
    const label = (on: boolean) => moreItems({ ...all, fullScreen: { on, toggle: run } }).find((item) => item.id === 'full-screen')!.label;
    expect([label(false), label(true)]).toEqual(['Full screen', 'Exit full screen']);
  });

  it('has Find similar there but off, with the reason, for an event that can’t be asked by', () => {
    const [item] = moreItems({ ...nothing, similar: { off: 'This event has no picture to go by.', run } });
    expect(item).toMatchObject({ label: 'Find similar', off: true, title: 'This event has no picture to go by.' });
    expect(item.run).toBeUndefined();
  });

  it('says why the stream is the one it is', () => {
    const [stream] = moreItems({ ...all, stream: { label: 'SD', note: 'Showing the sub stream: the 4K stream fell behind', amber: true, open: run } });
    expect(stream).toMatchObject({ label: 'Stream · SD', says: 'Stream · SD, Showing the sub stream: the 4K stream fell behind', amber: true });
  });

  it('gives the ⋯ button only to what opens from it', () => {
    const got: unknown[][] = [];
    const button = {} as HTMLElement;
    for (const item of moreItems({ ...all, fullScreen: { on: false, toggle: (...args: unknown[]) => { got.push(args); } }, keys: (...args: unknown[]) => { got.push(args); } })) {
      if (item.id === 'full-screen' || item.id === 'keys') item.run!(button);
    }
    expect(got).toEqual([[], [button]]);
  });
});
