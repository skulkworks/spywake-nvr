// Look again at kept video (docs/api.md, /reruns): the days that have some, how one stands in words, and following it while it goes on. Plain TypeScript, for the camera's Advanced detection page, the Detection page and their tests.
import type { Rerun, RerunDay, Reruns } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { dayAndMonth, modelTitle } from '../events/found-later';
import { formatDayLabel } from '../timeline/timezone';

export const LOOK_AGAIN_CAPABILITY = 'analysis.reruns.v1';

/** What it does, under the group: the one place all of it is said. */
export const LOOK_AGAIN_FOOTNOTE = 'The detector goes over video from before, and what it finds that isn’t there yet is added to Events, marked “Found later”. The events you have stay as they are, and nobody gets an alert.';

const count = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** "12 minutes", "3 hours", "2 days": about how long, never less than a minute. */
export function about(seconds: number): string {
  const minutes = Math.max(1, Math.round(seconds / 60));
  if (minutes < 100) return minutes >= 55 && minutes <= 65 ? '1 hour' : count(minutes, 'minute');
  const hours = Math.round(minutes / 60);
  return hours < 48 ? count(hours, 'hour') : count(Math.round(hours / 24), 'day');
}

const hoursOf = (us: number) => about(us / 1e6);
const sum = (days: readonly RerunDay[], of: (day: RerunDay) => number) => days.reduce((all, day) => all + of(day), 0);

/** The days to go back to, the newest first: those with video, all from before `before` when that is given. */
export const eligible = (days: readonly RerunDay[], before: number | null): readonly RerunDay[] =>
  days.filter((day) => before === null || day.start_us < before);

/** How far back can be chosen: each day with video by its name, the oldest as all there is. */
export function backTo(days: readonly RerunDay[], nowUs: number, zone: string): readonly { readonly value: number; readonly label: string }[] {
  return days.map((day, n) => {
    const label = formatDayLabel(day.start_us, nowUs, zone);
    const name = label === 'Today' || label === 'Yesterday' ? label : dayAndMonth(day.start_us, zone);
    return { value: day.start_us, label: n > 0 && n === days.length - 1 ? `${name}, everything there is` : name };
  });
}

/** What is asked when going back to the day that starts at `from`. */
export function range(days: readonly RerunDay[], from: number): { readonly start_us: number; readonly end_us: number } | null {
  const chosen = days.filter((day) => day.start_us >= from);
  return chosen.length ? { start_us: chosen.at(-1)!.start_us, end_us: chosen[0]!.end_us } : null;
}

/** "3 days have video, 14 hours of it. It takes about 2 hours, longer while the cameras are busy: they always come first." */
export function willTake(days: readonly RerunDay[], from: number): string {
  const chosen = days.filter((day) => day.start_us >= from);
  const video = `${chosen.length === 1 ? 'That day has' : `Those ${chosen.length} days have`} ${hoursOf(sum(chosen, (day) => day.video_us))} of video.`;
  return `${video} It takes about ${about(sum(chosen, (day) => day.takes_s))}, longer while the cameras need the detector: they always come first.`;
}

const OVER: ReadonlySet<Rerun['state']> = new Set(['finished', 'stopped', 'failed']);
export const isOver = (look: Rerun) => OVER.has(look.state);
/** It can be paused and stopped. */
export const goesOn = (look: Rerun) => !isOver(look) && look.state !== 'taking_away';

/** "3 events added" with where it stands, "No new events" once it is over without. */
const added = (look: Rerun) => (look.added ? `${count(look.added, 'event')} added` : isOver(look) ? 'No new events' : 'nothing new yet');

/** "27 December", or "24 to 27 December" and "28 November to 3 December". */
export function daysOf(look: Pick<Rerun, 'start_us' | 'end_us'>, zone: string): string {
  const [first, last] = [dayAndMonth(look.start_us, zone), dayAndMonth(look.end_us - 1, zone)];
  if (first === last) return first;
  const [day, month] = first.split(' ');
  return last.endsWith(` ${month}`) ? `${day} to ${last}` : `${first} to ${last}`;
}

/** How a look again stands, in a line or two. */
export function lookWords(look: Rerun, zone: string): string {
  const cameras = look.camera_ids.length > 1 ? ` of ${look.camera_ids.length} cameras` : '';
  const of = `${daysOf(look, zone)}${cameras}`;
  const by = look.model ? ` with ${modelTitle(look.model)}` : '';
  if (look.state === 'taking_away') return look.reason === 'disk' ? 'What was added is taken away once the pictures’ disk is back.' : 'Taking away what was added…';
  if (isOver(look)) {
    const unread = look.unread_days ? ` ${count(look.unread_days, 'day')} of video couldn’t be read.` : '';
    const how = look.state === 'finished' ? '' : look.state === 'stopped' ? ' It was stopped before the end.' : ' It ended: there is no detector to look with.';
    return `${added(look)} from ${of}${by}.${how}${unread}`;
  }
  const part = look.total_us ? Math.min(99, Math.floor((100 * look.done_us) / look.total_us)) : 0;
  const far = `${of}: ${part}% done, ${added(look)}.`;
  if (look.state === 'paused') return `Paused. ${far}`;
  if (look.state === 'queued') return `${of}: it begins when the one before is done.`;
  const waits = look.reason === 'check' ? 'Waiting: a check of a day goes first.' : look.reason === 'disk' ? 'Waiting: the disk can’t be used now.' : 'Waiting: the cameras need the detector.';
  if (look.state === 'waiting') return `${waits} ${far}`;
  return `${far}${look.left_s == null || !look.done_us ? '' : ` About ${about(look.left_s)} left.`}`;
}

/** The look a page tells of: the one of its camera that goes on, or else the last. On the Detection page (`cameraId` null) one of several of the server's `cameras`, or of the only one. */
export function lookOf(looks: readonly Rerun[], cameraId: string | null, cameras: number): Rerun | null {
  const mine = looks.filter((look) => (cameraId === null ? look.camera_ids.length > 1 || cameras === 1 : look.camera_ids.includes(cameraId)));
  return mine.filter((look) => !isOver(look)).at(-1) ?? mine[0] ?? null;
}

/** What following the looks needs of the server. */
export interface LookServer {
  looksAgain(signal?: AbortSignal): Promise<Result<Reruns>>;
}

/** Reads how the looks stand for as long as a page shows them: often while one goes on. */
export class Looks {
  private timer: ReturnType<typeof setTimeout> | null = null;
  private ended = false;
  private turn = 0;

  constructor(private readonly server: LookServer, private readonly changed: (now: Reruns) => void, private readonly often = 2_000, private readonly seldom = 60_000) {}

  /** Reads now, and from then on. An answer that a newer read overtook is dropped. */
  async read(): Promise<void> {
    if (this.timer) clearTimeout(this.timer);
    const turn = ++this.turn;
    const read = await this.server.looksAgain();
    if (this.ended || turn !== this.turn) return;
    if (read.ok) this.changed(read.value);
    const busy = !read.ok || read.value.items.some((look) => !isOver(look) && look.state !== 'paused');
    this.timer = setTimeout(() => void this.read(), busy ? this.often : this.seldom);
  }

  end(): void {
    this.ended = true;
    if (this.timer) clearTimeout(this.timer);
  }
}
