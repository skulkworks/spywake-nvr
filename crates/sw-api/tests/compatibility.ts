// Compile against the checked-in declarations with tsc --strict --noEmit.
import type { MediaCommand, MediaConnection, MediaReply, Probe, PutCamera, ReadSetting, Resource } from "../generated/api";

export const laterResource: Resource = { kind: "zone", data: { active: true } };
export const laterSetting: ReadSetting = { key: "zone_labels", value: ["gate"] };
export const remoteCredit: MediaCommand = {
  type: "playback", request: 4, lane: 2,
  action: { op: "credit", for_request: 3, pictures: 64 },
};

declare const existing: PutCamera;
// @ts-expect-error The writable profile names are closed.
export const badCamera: PutCamera = { ...existing, endpoints: { main: null, sub: null, third: null } };

export const archiveWindow: MediaConnection = {
  instance: "00000000-0000-4000-8000-000000000099", purpose: "archive",
};
export const exactResume: MediaCommand = {
  type: "playback", request: 7, lane: 2,
  action: { op: "play", at_us: 20000000, sequence: 400, rate_quarters: 4, exact_start: true },
};
declare const measured: Probe;
export const futureCodec: Probe = { ...measured, codec: "av1" };
export const futureClose: MediaReply = { type: "closed", lane: 2, reason: "future" };
