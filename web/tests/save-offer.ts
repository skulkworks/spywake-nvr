// What the Save menu offers, for the tests that draw it.
import type { SaveOffer } from '../src/ui/camera-save';

const nothing = () => {};
export const saving = (change: Partial<SaveOffer> = {}): SaveOffer => ({
  time: '15:00:00', overStill: false, snapshots: [{ label: 'Snapshot', boxes: null }], canSnapshot: true, onsnapshot: nothing,
  eventLabel: null, eventOff: null, eventHint: null, onevent: nothing, lengths: [{ label: '30 s', us: 30_000_000, off: null }], onlength: nothing,
  sound: null, soundNote: null, onsound: nothing, busy: false, onopen: nothing, ...change,
});
