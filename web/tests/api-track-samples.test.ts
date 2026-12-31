// The generated contract's track sample types, checked by the type checker (`pnpm check`): GET /tracks/{id} keeps its
// six-element sample, and only GET /cameras/{id}/tracks has the optional seventh, the still bit.
import { expectTypeOf, it } from 'vitest';
import type { CameraTrack, CameraTrackSample, CameraTracks, TimeUs, TrackDetail, TrackSample } from '../src/lib/sw/api';

it('a single track’s sample is six elements; a camera’s tracks may carry the still bit as a seventh', () => {
  expectTypeOf<TrackSample>().toEqualTypeOf<[TimeUs, number, number, number, number, number]>();
  expectTypeOf<NonNullable<TrackDetail['samples']>[number]>().toEqualTypeOf<TrackSample>();
  expectTypeOf<CameraTrackSample>().toEqualTypeOf<[TimeUs, number, number, number, number, number, (0 | 1)?]>();
  expectTypeOf<CameraTracks['tracks'][number]>().toEqualTypeOf<CameraTrack>();
  expectTypeOf<NonNullable<CameraTrack['samples']>[number]>().toEqualTypeOf<CameraTrackSample>();
});
