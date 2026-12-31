// The client's estimate of the server's clock (docs/api.md: the server's time is the one every footage time is on, and
// a client draws a recording run "to now with the client's clock", read as this estimate). Taken from `/info`'s
// `now_us`: the server's time minus this device's time at the middle of the request, which is when the server most
// likely read its clock. Every time footage is compared with now uses `serverNowUs`, never the device's own time.

/** The server's time minus this device's, in microseconds, from a reply sent at `sentMs` and received at `receivedMs`. */
export function serverOffsetUs(serverNowUs: number, sentMs: number, receivedMs: number): number {
  const middleUs = ((sentMs + receivedMs) / 2) * 1_000;
  return Math.round(serverNowUs - middleUs);
}

/** The server's time now, in whole microseconds, from this device's time `deviceMs` and the offset. */
export function serverNowUs(deviceMs: number, offsetUs: number): number {
  return Math.round(deviceMs * 1_000 + offsetUs);
}
