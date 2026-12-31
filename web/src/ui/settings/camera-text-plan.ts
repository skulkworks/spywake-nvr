import type { PutPlanVideo, VideoOutcome } from '../../lib/sw/api';

export function cameraTextRequest(cameraId: string, version: number): PutPlanVideo {
  return {
    scope: 'camera_text', stream: 'main', targets: [{ camera_id: cameraId, version }],
    settings: [{ key: 'osd_clock', value: false }, { key: 'osd_title', value: false }],
  };
}

export function cameraTextReview(outcome: VideoOutcome | undefined): 'ready' | 'already-off' | 'manual' | 'retry' {
  switch (outcome?.state) {
    case 'ready': return 'ready';
    case 'verified': return 'already-off';
    case 'unsupported': return 'manual';
    default: return 'retry';
  }
}
