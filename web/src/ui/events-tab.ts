// Today's count on the Events tab ("Getting around"): the server's count of today's events with the browser's default filter (object incidents on every camera, and plain motion too where it is listed), from GET /activity/days, kept current as the mirror shows changes (DayCounts asks again at most every 15 s) and moved to the new day at local midnight. The check for a new day runs only while the page is shown, and checks at once when the page is shown again.
import { ALL_EVENT_KINDS, OBJECT_AND_LEFT_KINDS } from './events/filter';
import type { SessionEvents } from './session';
import type { PlainMotionSetting } from './timeline/events';
import { localDayKeyOf } from './timeline/timezone';

/** How often the tab checks whether the server's day has turned. */
const DAY_CHECK_MS = 60_000;

/** The timer and the page's visibility the tab's check uses; replaced in tests. */
export interface TabTimers {
  every(ms: number, run: () => void): () => void;
  isHidden(): boolean;
  onVisibility(listener: () => void): () => void;
}

const browserTimers: TabTimers = {
  every(ms, run) {
    const timer = setInterval(run, ms);
    return () => clearInterval(timer);
  },
  isHidden: () => document.hidden,
  onVisibility(listener) {
    document.addEventListener('visibilitychange', listener);
    return () => document.removeEventListener('visibilitychange', listener);
  },
};

type SetCount = (count: number | null) => void;
/** A count under way, with everyone who shows it. */
interface SharedCount {
  readonly key: string;
  readonly timers: TabTimers;
  readonly showing: Set<{ readonly set: SetCount }>;
  count: number | null;
  stop: () => void;
}
/** The counts under way of each sign-in: one, but for the moment a setting changes. */
const counting = new WeakMap<SessionEvents, SharedCount[]>();

/**
 * Shows today's count; `set` hears it (null while it loads). The count is of what the browser lists by default: object
 * incidents, and plain motion too when `plainMotion` is listed. The sign-in has one count, whoever shows it (the top
 * bar, and the bar over a camera's picture): a second one is told what the first knows at once, and asks the server for
 * nothing. Returns the function that stops showing it; the last one stops the count.
 */
export function todayCountFor(
  events: SessionEvents,
  timeZone: string,
  serverNowUs: () => number,
  set: SetCount,
  plainMotion: PlainMotionSetting = 'faint',
  timers: TabTimers = browserTimers,
  includeCamera = false,
): () => void {
  const key = JSON.stringify([timeZone, plainMotion === 'listed', includeCamera]);
  const all = counting.get(events) ?? [];
  counting.set(events, all);
  let shared = all.find((each) => each.key === key && each.timers === timers);
  const mine = { set };
  if (shared) {
    shared.showing.add(mine);
    set(shared.count);
  } else {
    const made: SharedCount = { key, timers, showing: new Set([mine]), count: null, stop: () => {} };
    all.push(made);
    made.stop = countToday(events, timeZone, serverNowUs, (count) => {
      made.count = count;
      for (const each of [...made.showing]) each.set(count);
    }, plainMotion, timers, includeCamera);
    shared = made;
  }
  const from = shared;
  return () => {
    if (!from.showing.delete(mine)) return;
    set(null);
    if (from.showing.size > 0) return;
    all.splice(all.indexOf(from), 1);
    from.stop();
  };
}

/** Counts until the function it returns is called. */
function countToday(
  events: SessionEvents,
  timeZone: string,
  serverNowUs: () => number,
  set: SetCount,
  plainMotion: PlainMotionSetting,
  timers: TabTimers,
  includeCamera: boolean,
): () => void {
  const counts = events.dayCounts();
  let today = localDayKeyOf(serverNowUs(), timeZone);
  const filter = {
    kinds: plainMotion === 'listed'
      ? (includeCamera ? ['camera', ...ALL_EVENT_KINDS] : ALL_EVENT_KINDS)
      : (includeCamera ? ['camera', ...OBJECT_AND_LEFT_KINDS] : OBJECT_AND_LEFT_KINDS),
  };
  const ask = () => counts.setQuery({ filter, days: [today] });
  const publish = () => set(counts.days.get(today)?.count ?? null);
  const check = () => {
    const next = localDayKeyOf(serverNowUs(), timeZone);
    if (next === today) return;
    today = next;
    ask();
    publish();
  };
  const unsubscribe = counts.subscribe(publish);
  ask();
  publish();
  let stopTimer: (() => void) | null = null;
  const follow = () => {
    if (timers.isHidden()) {
      stopTimer?.();
      stopTimer = null;
    } else if (!stopTimer) {
      check();
      stopTimer = timers.every(DAY_CHECK_MS, check);
    }
  };
  const stopVisibility = timers.onVisibility(follow);
  follow();
  return () => {
    stopVisibility();
    stopTimer?.();
    stopTimer = null;
    unsubscribe();
    counts.dispose();
  };
}
