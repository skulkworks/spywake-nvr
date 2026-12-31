// Camera's own events settings helpers: mode options with one help line each, and the
// one-line worker status shown under the setting from health.camera_events.
import type { CameraEventsHealth, CameraEventsMode } from '../../lib/sw/api';

type CameraEventsOption = {
  readonly value: CameraEventsMode;
  readonly label: string;
  readonly help: string;
};

export const CAMERA_EVENTS_MODES: readonly CameraEventsOption[] = [
  { value: 'off', label: 'Off', help: 'Ignore events reported by the camera.' },
  { value: 'observe', label: 'Watch only', help: 'Listen and record what the camera sends without making events.' },
  { value: 'incidents', label: 'Make events', help: 'Show what the camera reports in Events and on the timeline.' },
  { value: 'hint', label: 'Help detection', help: 'Also wake detection briefly when the camera reports something.' },
];

export function cameraEventsLabel(mode: CameraEventsMode | null | undefined): string {
  const target = mode ?? 'off';
  return CAMERA_EVENTS_MODES.find((each) => each.value === target)?.label ?? target;
}

type CameraEventsStatusLine = {
  readonly text: string;
  readonly stopped: boolean;
};

/** One-line state from `health.camera_events`, flagging stopped states so the page links to the camera's web page. */
export function cameraEventsStatus(
  health: CameraEventsHealth | null | undefined,
  mode: CameraEventsMode | null | undefined,
): CameraEventsStatusLine | null {
  if (!health) return null;
  const error = health.error?.trim();
  if (error) {
    const stopped = /stopped/i.test(error) || health.state === 'auth_failed' || health.state === 'not_supported';
    return { text: error, stopped };
  }
  switch (health.state) {
    case 'ok':
      return { text: 'Receiving', stopped: false };
    case 'not_supported':
      return { text: 'Camera events stopped: events not supported', stopped: true };
    case 'auth_failed':
      return { text: 'Camera events stopped: login refused', stopped: true };
    case 'retrying':
      return { text: 'Waiting before subscribing', stopped: false };
    case 'off':
      return (mode ?? 'off') === 'off' ? null : { text: 'Off', stopped: false };
  }
}
