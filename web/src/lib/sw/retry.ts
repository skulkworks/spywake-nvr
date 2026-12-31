/**
 * How long a check that the server is there (`GET /info`) may take before the client counts it as not answered:
 * a server that never answers must not hold up a retry or keep the client from saying so.
 */
export const PROBE_DEADLINE_MS = 5_000;

/** Why a media socket ended, when it was the connection and nothing the server said. */
export const MEDIA_LOST = 'Media disconnected.';
export const MEDIA_TIMED_OUT = 'The media upgrade timed out.';

export class Backoff {
  private failures = 0;

  delay() {
    const cap = Math.min(10_000, 250 * 2 ** this.failures);
    this.failures++;
    return cap * (0.5 + Math.random() * 0.5);
  }

  reset() { this.failures = 0; }
}

/**
 * How long the client waits before it tries the server again while it can't reach it: 1, 2, 4 and 8 s, then every 15 s, each spread by up to a fifth either way so tabs that
 * lose the server together do not all try together. The caller says the moment it chose, so
 * "Trying again in 4 s." counts down to the try itself.
 */
export const RECONNECT_DELAYS_MS = [1_000, 2_000, 4_000, 8_000, 15_000] as const;
/** How far each wait may move either way, as a share of it. */
export const RECONNECT_SPREAD = 0.2;

export class ReconnectBackoff {
  private failures = 0;

  constructor(private readonly random: () => number = Math.random) {}

  delay() {
    const base = RECONNECT_DELAYS_MS[Math.min(this.failures, RECONNECT_DELAYS_MS.length - 1)];
    this.failures++;
    return Math.round(base * (1 - RECONNECT_SPREAD + 2 * RECONNECT_SPREAD * this.random()));
  }

  reset() { this.failures = 0; }
}
