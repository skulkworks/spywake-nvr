// What kind of computer the server runs on, for the few words that have to differ. `/info` doesn't name the platform; a
// Linux server is told by the capability only it has.

/** The server finds out itself what the detector runs on, and says so in health (docs/api.md "Where the detector runs"). */
export const DETECTOR_PLACE = 'analysis.detector_place';

/** Whether the server runs on Linux. */
export const onLinux = (capabilities: readonly string[] | undefined): boolean => capabilities?.includes(DETECTOR_PLACE) ?? false;
