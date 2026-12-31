import { describe, expect, it } from 'vitest';
import type { VideoOutcome } from '../src/lib/sw/api';
import { cameraTextRequest, cameraTextReview } from '../src/ui/settings/camera-text-plan';

describe('camera text plan', () => {
  it('requests only the two off values for one versioned camera', () => {
    expect(cameraTextRequest('camera', 3)).toEqual({
      scope: 'camera_text', stream: 'main', targets: [{ camera_id: 'camera', version: 3 }],
      settings: [{ key: 'osd_clock', value: false }, { key: 'osd_title', value: false }],
    });
  });
  it.each([['ready', 'ready'], ['verified', 'already-off'], ['unsupported', 'manual'], ['failed', 'retry']] as const)(
    'shows the appropriate action for %s', (state, review) => {
      const outcome: VideoOutcome = {
        camera_id: 'camera', state, fields: [], warnings: [],
        before_daily_bytes: null, after_daily_bytes: null, probe: null,
      };
      expect(cameraTextReview(outcome)).toBe(review);
    },
  );
});
