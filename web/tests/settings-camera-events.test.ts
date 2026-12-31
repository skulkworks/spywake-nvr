import { describe, expect, it } from 'vitest';
import {
  CAMERA_EVENTS_MODES,
  cameraEventsStatus,
} from '../src/ui/settings/camera-events';

describe('camera-events settings helpers', () => {
  it('defines the four modes with labels and one help line each', () => {
    expect(CAMERA_EVENTS_MODES.map((m) => [m.value, m.label])).toEqual([
      ['off', 'Off'],
      ['observe', 'Watch only'],
      ['incidents', 'Make events'],
      ['hint', 'Help detection'],
    ]);
    for (const mode of CAMERA_EVENTS_MODES) {
      expect(mode.help.trim().length).toBeGreaterThan(0);
      expect(mode.help).not.toContain('\n');
    }
  });

  it('formats the worker state from health in one line and marks stopped states', () => {
    expect(cameraEventsStatus(null, 'off')).toBeNull();
    expect(cameraEventsStatus({ state: 'off' }, 'off')).toBeNull();
    expect(cameraEventsStatus({ state: 'off' }, 'incidents')).toEqual({ text: 'Off', stopped: false });
    expect(cameraEventsStatus({ state: 'ok' }, 'incidents')).toEqual({ text: 'Receiving', stopped: false });
    expect(cameraEventsStatus({ state: 'retrying' }, 'incidents')).toEqual({ text: 'Waiting before subscribing', stopped: false });
    expect(cameraEventsStatus({ state: 'retrying', error: 'Camera events stopped: temporary error' }, 'incidents')).toEqual({
      text: 'Camera events stopped: temporary error',
      stopped: true,
    });
    expect(cameraEventsStatus({ state: 'auth_failed', error: 'Camera events stopped: login refused' }, 'incidents')).toEqual({
      text: 'Camera events stopped: login refused',
      stopped: true,
    });
    expect(cameraEventsStatus({ state: 'auth_failed' }, 'incidents')).toEqual({
      text: 'Camera events stopped: login refused',
      stopped: true,
    });
    expect(cameraEventsStatus({ state: 'not_supported' }, 'incidents')).toEqual({
      text: 'Camera events stopped: events not supported',
      stopped: true,
    });
  });
});
