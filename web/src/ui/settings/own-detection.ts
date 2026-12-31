// A camera that detects by itself (capability `analysis.camera_detection`): the words of the Who detects row, from the
// camera's setting and what its health says (`camera_detection`). A camera may offer a metadata stream and never send a
// person or a vehicle on it, so what the row says goes by whether a detection has ever arrived.
import type { CameraAnalysisValues, CameraDetectionHealth } from '../../lib/sw/api';
import { agoWords, type Now } from './event-backup';
import type { RowLine } from './lines';

export const CAMERA_DETECTION = 'analysis.camera_detection';

export const DETECTED_BY = [
  { value: 'spywake', label: 'Spywake' },
  { value: 'camera', label: 'The camera' },
] as const;

/** Whether the camera is set to detect by itself. */
export const byCamera = (values: Pick<CameraAnalysisValues, 'detected_by'>): boolean => values.detected_by === 'camera';

export const detectedByWords = (values: Pick<CameraAnalysisValues, 'detected_by'>): string => (byCamera(values) ? 'the camera' : 'Spywake');

/** Whether The camera can be chosen: not where the camera is known to send nothing of the kind. */
export const canDetectItself = (health: CameraDetectionHealth | null | undefined): boolean => health?.offered !== false;

/** The line under Who detects: what is known of the camera's own detection, amber while nothing is detected because of it. */
export function ownDetectionLine(own: boolean, health: CameraDetectionHealth | null | undefined, now: Now): RowLine | null {
  if (!own) {
    if (health?.offered === false) return { tone: 'info', text: 'This camera doesn’t send what it detects, so Spywake does it.' };
    if (health?.offered) return { tone: 'info', text: 'This camera may send what it detects. Not every camera that says so does.' };
    if (health?.offered === null) return { tone: 'info', text: 'Choose The camera and Spywake asks it whether it sends what it detects.' };
    return null;
  }
  const nothing = 'Nothing is detected on this camera until then.';
  switch (health?.state) {
    case 'not_offered':
      return { tone: 'slow', text: 'This camera doesn’t send what it detects, so nothing is detected on it. Choose Spywake.' };
    case 'refused':
      return { tone: 'slow', text: `This camera turned down the connection for its detections. It’s tried again. ${nothing}` };
    case 'login_refused':
      return { tone: 'slow', text: `This camera refused the login for its detections, so nothing is detected on it.` };
    case 'lost':
      return { tone: 'slow', text: `The connection for this camera’s detections broke. It’s tried again. ${nothing}` };
  }
  const last = health?.last_detection_us;
  if (last == null) return { tone: 'slow', text: 'This camera hasn’t sent any detections yet. Until it does, nothing is detected on it and it sends no alerts.' };
  return { tone: 'info', text: `Last detection from this camera: ${agoWords(last, now)}.` };
}
