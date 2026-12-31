// Settings → Notifications, the parts with logic in them, in plain
// TypeScript so they are tested without a browser:
// - the rule sheet's choices and what of a rule it can't express ("custom" parts, kept exactly when the rest is saved):
//   the Events choice, the schedule as days and one from–to time (split into the server's intervals, one day each, and
//   joined back only when the intervals are exactly that), and the cooldown;
// - the line each rule shows, built from what it really matches;
// - a channel's status (Working or Failing, from its latest delivery's outcome) and the words for a delivery;
// - the receiver a person types when adding a channel or replacing its receiver, checked before it is sent.
// Secrets (a receiver's address, header values, signing secret, server, topic and token) pass through here only from
// the sheet that took them to the request that sends them: nothing here keeps them.
import type {
  ChannelSettings, ChannelType, NotificationChannel, NotificationDelivery, NotificationRule, NotificationSchedule,
  Weekday, WeeklyInterval,
} from '../../lib/sw/api';
import { minuteText } from '../time-format';
import { NO_ATTENTION, type Attention } from './sections';
import { emailProblem, emailSettings, emptyEmail, type EmailDraft } from './email-receiver';
import { emptyMqtt, mqttProblem, mqttSettings, type MqttDraft } from './mqtt-receiver';
import { capital, namesText } from '../words';
import { ALSO_WHEN_HOME, alsoWhenHome, ONLY_WHEN_HOME, ruleWhen } from '../house-mode';

export const DAYS: readonly Weekday[] = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
export const DAY_LABELS: Readonly<Record<Weekday, string>> = { mon: 'Mon', tue: 'Tue', wed: 'Wed', thu: 'Thu', fri: 'Fri', sat: 'Sat', sun: 'Sun' };
const MINUTES_IN_DAY = 1440;

// --- The schedule --------------------------------------------------------------------------------------------------

/**
 * The sheet's "Only at certain times": the days it starts on and one from–to time, in minutes after midnight in the
 * server's time zone. An end at or before the start runs past midnight into the next day; an end of 0 is midnight.
 */
export type Times = { readonly days: readonly Weekday[]; readonly start: number; readonly end: number };

/** "At" as the sheet shows it: any time, certain times, or a schedule the sheet can't express (kept as it is). */
export type At = { readonly kind: 'any' } | ({ readonly kind: 'times' } & Times) | { readonly kind: 'custom' };

const nextDay = (day: Weekday): Weekday => DAYS[(DAYS.indexOf(day) + 1) % 7];

function sortIntervals(intervals: readonly WeeklyInterval[]): WeeklyInterval[] {
  return [...intervals].sort((a, b) => DAYS.indexOf(a.day) - DAYS.indexOf(b.day) || a.start_minute - b.start_minute || a.end_minute - b.end_minute);
}

/**
 * The server's intervals for `times`, one day each: a time that runs past midnight is stored as two, such as Mon
 * 22:00–24:00 and Tue 00:00–06:00. A from and to at the same time is the whole 24 hours from it.
 */
export function splitTimes(times: Times): WeeklyInterval[] {
  const out: WeeklyInterval[] = [];
  for (const day of DAYS.filter((each) => times.days.includes(each))) {
    if (times.end > times.start) {
      out.push({ day, start_minute: times.start, end_minute: times.end });
      continue;
    }
    out.push({ day, start_minute: times.start, end_minute: MINUTES_IN_DAY });
    if (times.end > 0) out.push({ day: nextDay(day), start_minute: 0, end_minute: times.end });
  }
  return sortIntervals(out);
}

function sameIntervals(a: readonly WeeklyInterval[], b: readonly WeeklyInterval[]): boolean {
  if (a.length !== b.length) return false;
  const x = sortIntervals(a);
  const y = sortIntervals(b);
  return x.every((each, i) => each.day === y[i].day && each.start_minute === y[i].start_minute && each.end_minute === y[i].end_minute);
}

/**
 * The days and one from–to time a schedule's intervals are exactly, or null when they are something else (several
 * intervals on a day, different times on different days, a pair across midnight that isn't exactly that pair).
 */
export function joinIntervals(intervals: readonly WeeklyInterval[]): Times | null {
  if (!intervals.length) return null;
  for (const candidate of intervals) {
    const start = candidate.start_minute;
    const ends = candidate.end_minute === MINUTES_IN_DAY
      ? [...new Set([
        ...intervals.filter((each) => each.day === nextDay(candidate.day) && each.start_minute === 0 && each.end_minute < MINUTES_IN_DAY && start > 0)
          .map((each) => each.end_minute),
        0,
      ])]
      : [candidate.end_minute];
    for (const end of ends) {
      const stored = end > start ? end : MINUTES_IN_DAY;
      const days = DAYS.filter((day) => intervals.some((each) => each.day === day && each.start_minute === start && each.end_minute === stored));
      const times = { days, start, end };
      if (sameIntervals(splitTimes(times), intervals)) return times;
    }
  }
  return null;
}

/** "At" for a rule's schedule: custom when it is in another time zone than the server's, or isn't one from–to time. */
export function atOf(schedule: NotificationSchedule | null | undefined, serverZone: string): At {
  if (!schedule) return { kind: 'any' };
  if (schedule.zone !== serverZone) return { kind: 'custom' };
  const times = joinIntervals(schedule.intervals);
  return times ? { kind: 'times', ...times } : { kind: 'custom' };
}

/** The schedule a rule stores for "At" (any time is null); a custom one is left as it was by the caller. */
export function scheduleOf(at: Exclude<At, { kind: 'custom' }>, serverZone: string): NotificationSchedule | null {
  if (at.kind === 'any') return null;
  return { zone: serverZone, intervals: splitTimes(at) };
}

/** "Mon–Fri", "Sat, Sun", "Mon, Wed, Fri"; every day is "" (nothing to say). */
export function daysWords(days: readonly Weekday[]): string {
  const on = DAYS.filter((day) => days.includes(day));
  if (on.length === 7) return '';
  const runs: Weekday[][] = [];
  for (const day of on) {
    const last = runs.at(-1);
    if (last && DAYS.indexOf(day) === DAYS.indexOf(last.at(-1)!) + 1) last.push(day);
    else runs.push([day]);
  }
  return runs.map((run) => run.length >= 3 ? `${DAY_LABELS[run[0]]}–${DAY_LABELS[run.at(-1)!]}` : run.map((day) => DAY_LABELS[day]).join(', ')).join(', ');
}

/** "Mon–Fri 22:00 – 06:00", "22:00 – 06:00" every day; the same from and to is all day. */
export function timesWords(times: Times): string {
  const days = daysWords(times.days);
  const span = times.start === times.end ? 'all day' : `${minuteText(times.start)} – ${minuteText(times.end)}`;
  return days ? `${days} ${span}` : span;
}

// --- Events --------------------------------------------------------------------------------------------------------

/** The three top-level classes the sheet offers as chips, in the design's order. */
export const CLASS_CHOICES = [
  { code: 1, label: 'People', one: 'Person' },
  { code: 2, label: 'Vehicles', one: 'Vehicle' },
  { code: 3, label: 'Animals', one: 'Animal' },
] as const;
const TOP = new Set<number>(CLASS_CHOICES.map((each) => each.code));

/**
 * The sheet's Events choice: people, vehicles or animals (kind object, with the chosen top-level classes; none means
 * any), plain motion (kind motion), any event (both kinds, no classes), or what the sheet can't express (species, both
 * kinds with classes, motion with classes, a kind it doesn't know), kept as it is.
 */
export type Events =
  | { readonly kind: 'objects'; readonly classes: readonly number[] }
  | { readonly kind: 'motion' }
  | { readonly kind: 'any' }
  | { readonly kind: 'custom' };

const objectOnly = (kinds: readonly string[]) => kinds.length === 0 || (kinds.length === 1 && kinds[0] === 'object');

export function eventsOf(rule: Pick<NotificationRule, 'kinds' | 'classes'>): Events {
  const kinds = rule.kinds ?? [];
  const classes = rule.classes ?? [];
  if (objectOnly(kinds) && classes.every((code) => TOP.has(code))) return { kind: 'objects', classes };
  if (kinds.length === 1 && kinds[0] === 'motion' && !classes.length) return { kind: 'motion' };
  if (kinds.length === 2 && kinds.includes('object') && kinds.includes('motion') && !classes.length) return { kind: 'any' };
  return { kind: 'custom' };
}

/**
 * The rule with the sheet's Events choice written in. People, vehicles or animals keeps the rule's own way of saying
 * "object only" (no kinds, or `object`) when it already said it, so an untouched choice writes what was there.
 */
export function withEvents<R extends Pick<NotificationRule, 'kinds' | 'classes'>>(rule: R, events: Exclude<Events, { kind: 'custom' }>): R {
  switch (events.kind) {
    case 'objects':
      return {
        ...rule,
        kinds: objectOnly(rule.kinds ?? []) ? [...(rule.kinds ?? [])] : ['object'],
        classes: CLASS_CHOICES.map((each) => each.code).filter((code) => events.classes.includes(code)),
      };
    case 'motion':
      return { ...rule, kinds: ['motion'], classes: [] };
    case 'any':
      return { ...rule, kinds: ['object', 'motion'], classes: [] };
  }
}

/** The Events choice Replace… starts from for a custom one: people, vehicles or animals, with the top-level classes it named. */
export function replacementEvents(rule: Pick<NotificationRule, 'classes'>): Exclude<Events, { kind: 'custom' }> {
  return { kind: 'objects', classes: (rule.classes ?? []).filter((code) => TOP.has(code)) };
}

/** A class code's name: "People" for a top-level class chosen in a rule, the species' own name ("Bear") otherwise. */
type ClassName = (code: number) => string;

/** "People", "People, vehicles", "Plain motion", "Any event", "Bear, mountain lion", "People or plain motion". */
export function eventsWords(rule: Pick<NotificationRule, 'kinds' | 'classes'>, className: ClassName): string {
  const events = eventsOf(rule);
  const named = (classes: readonly number[]) => sentence(classes.map((code) => {
    const top = CLASS_CHOICES.find((each) => each.code === code);
    return top ? top.label : className(code);
  }));
  switch (events.kind) {
    case 'objects':
      return events.classes.length ? named(events.classes) : 'People, vehicles or animals';
    case 'motion':
      return 'Plain motion';
    case 'any':
      return 'Any event';
    case 'custom': {
      const kinds = rule.kinds ?? [];
      const classes = rule.classes ?? [];
      const known = kinds.every((kind) => kind === 'object' || kind === 'motion');
      if (!known) return `Events of kind ${kinds.join(', ')}`;
      const things = classes.length ? named(classes) : 'People, vehicles or animals';
      if (objectOnly(kinds)) return things;
      if (kinds.length === 1) return `Plain motion with ${things.toLowerCase()} (never matches)`;
      // Motion has no classes, so a class filter leaves only the object events of those classes.
      return classes.length ? things : 'Any event';
    }
  }
}

/**
 * A rule's whole Events choice, for the rule review only: which kinds (the sheet's choice by its
 * name) and which classes, so two choices that match the same events still read differently, with a short note when
 * plain motion's part doesn't apply (motion has no class). The rule list keeps `eventsWords`, what the rule matches.
 */
function eventsReviewWords(rule: Pick<NotificationRule, 'kinds' | 'classes'>, className: ClassName): string {
  const kinds = rule.kinds ?? [];
  const classes = rule.classes ?? [];
  const motion = kinds.includes('motion');
  const objects = objectOnly(kinds) || kinds.includes('object');
  const known = kinds.every((kind) => kind === 'object' || kind === 'motion');
  const choice = !known ? `Events of kind ${kinds.join(', ')}`
    : objects && motion ? 'Any event'
    : motion ? 'Plain motion'
    : 'People, vehicles or animals';
  if (!classes.length) return objects && !motion && known ? `${choice}, any of them` : choice;
  const only = `only ${sentence(classes.map((code) => CLASS_CHOICES.find((each) => each.code === code)?.label ?? className(code))).toLowerCase()}`;
  if (known && motion && objects) return `${choice}, ${only} (plain motion has no class, so only those objects)`;
  if (known && motion) return `${choice}, ${only} (plain motion has no class, so this never matches)`;
  return `${choice}, ${only}`;
}

/** "People, vehicles" from ["People", "Vehicles"]: the first word keeps its capital, the rest are lower case. */
function sentence(words: readonly string[]): string {
  return words.map((word, i) => (i === 0 ? word : lowerFirst(word))).join(', ');
}

const lowerFirst = (word: string) => (word && word[0] === word[0].toUpperCase() && word.slice(1) !== word.slice(1).toUpperCase()
  ? word[0].toLowerCase() + word.slice(1) : word);

// --- Cooldown ------------------------------------------------------------------------------------------------------

const MINUTE_US = 60_000_000;
/** "At most once every": every time, 1, 5 or 15 minutes, 1 hour. */
export const COOLDOWNS: readonly { readonly us: number; readonly label: string }[] = [
  { us: 0, label: 'Every time' },
  { us: MINUTE_US, label: '1 minute' },
  { us: 5 * MINUTE_US, label: '5 minutes' },
  { us: 15 * MINUTE_US, label: '15 minutes' },
  { us: 60 * MINUTE_US, label: '1 hour' },
];

export const cooldownCustom = (us: number) => !COOLDOWNS.some((each) => each.us === us);

/** "5 minutes", "1 hour", "90 seconds", "2 hours 30 minutes". */
export function durationWords(us: number): string {
  const seconds = Math.round(us / 1_000_000);
  if (seconds % 60 !== 0) return seconds === 1 ? '1 second' : `${seconds} seconds`;
  const minutes = seconds / 60;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  const h = hours ? (hours === 1 ? '1 hour' : `${hours} hours`) : '';
  const m = rest ? (rest === 1 ? '1 minute' : `${rest} minutes`) : '';
  return [h, m].filter(Boolean).join(' ') || '0 seconds';
}

// --- A rule's line ---------------------------------------------------------------------------------------------------

/** What a rule's line needs to name things. Null names mean the item is gone (a removed camera, a deleted channel). */
export type Names = {
  readonly camera: (id: string) => string | null;
  readonly zone: (id: string) => string | null;
  readonly channel: (id: string) => string | null;
  readonly account?: (id: string) => string | null;
  readonly className: ClassName;
  /** The server's time zone, `/info.timezone`. */
  readonly serverZone: string;
};

/** "Front porch, Side gate", "every camera", "a removed camera". */
export function camerasWords(ids: readonly string[], names: Names): string {
  if (!ids.length) return 'every camera';
  const known = ids.map((id) => names.camera(id)).filter((name): name is string => name !== null);
  const removed = ids.length - known.length;
  const gone = removed === 1 ? 'a removed camera' : removed > 1 ? `${removed} removed cameras` : '';
  return [...known, gone].filter(Boolean).join(', ');
}

/** "Gate zone", "Gate, Path zones", "any zone". */
export function zonesWords(ids: readonly string[], names: Names): string {
  if (!ids.length) return 'any zone';
  const known = ids.map((id) => names.zone(id)).filter((name): name is string => name !== null);
  const removed = ids.length - known.length;
  const words = [...known, removed === 1 ? 'a removed zone' : removed > 1 ? `${removed} removed zones` : ''].filter(Boolean);
  const plural = ids.length > 1 ? 'zones' : 'zone';
  return known.length ? `${words.join(', ')} ${plural}` : words.join(', ');
}

/**
 * A schedule's intervals as a person reads them: a pair across midnight is one span ("Mon–Fri 22:00 – 06:00"), spans
 * with the same times are joined by their days, and the rest follow in day order ("Mon 21:00 – 00:00, Sat 10:00 – 12:00").
 */
export function intervalsWords(intervals: readonly WeeklyInterval[]): string {
  const sorted = sortIntervals(intervals);
  const paired = new Set<WeeklyInterval>();
  const spans: { readonly day: Weekday; readonly start: number; readonly end: number }[] = [];
  for (const each of sorted) {
    if (each.end_minute !== MINUTES_IN_DAY || each.start_minute === 0) continue;
    const next = sorted.find((other) => !paired.has(other) && other !== each && other.day === nextDay(each.day)
      && other.start_minute === 0 && other.end_minute < MINUTES_IN_DAY);
    if (!next) continue;
    paired.add(each);
    paired.add(next);
    spans.push({ day: each.day, start: each.start_minute, end: next.end_minute });
  }
  for (const each of sorted) {
    if (!paired.has(each)) spans.push({ day: each.day, start: each.start_minute, end: each.end_minute });
  }
  spans.sort((a, b) => DAYS.indexOf(a.day) - DAYS.indexOf(b.day) || a.start - b.start || a.end - b.end);
  const groups: { readonly start: number; readonly end: number; readonly days: Weekday[] }[] = [];
  for (const span of spans) {
    const group = groups.find((each) => each.start === span.start && each.end === span.end);
    if (group) {
      if (!group.days.includes(span.day)) group.days.push(span.day);
    } else {
      groups.push({ start: span.start, end: span.end, days: [span.day] });
    }
  }
  return groups.map((group) => {
    const all = group.start === 0 && group.end === MINUTES_IN_DAY;
    const span = all ? 'all day' : `${minuteText(group.start)} – ${minuteText(group.end)}`;
    const days = daysWords(group.days);
    return days ? `${days} ${span}` : span;
  }).join(', ') || 'never';
}

/**
 * A schedule in full, for comparing two (a review): "any time", "Mon–Fri 22:00 – 06:00", or a custom one's own
 * intervals, with its time zone when it isn't the server's.
 */
export function scheduleWords(schedule: NotificationSchedule | null | undefined, names: Names): string {
  const at = atOf(schedule, names.serverZone);
  if (at.kind === 'any') return 'any time';
  if (at.kind === 'times') return timesWords(at);
  const words = intervalsWords(schedule?.intervals ?? []);
  return schedule && schedule.zone !== names.serverZone ? `${words} (${schedule.zone})` : words;
}

/** "22:00 – 06:00", "any time", "custom times, set through the API (Europe/London)". */
function atWords(schedule: NotificationSchedule | null | undefined, names: Names): string {
  const at = atOf(schedule, names.serverZone);
  if (at.kind === 'any') return 'any time';
  if (at.kind === 'times') return timesWords(at);
  if (schedule && schedule.zone !== names.serverZone) return `custom times, set through the API (${schedule.zone})`;
  return 'custom times, set through the API';
}

/** Names every place a rule sends to. */
export function channelsWords(ids: readonly string[], names: Names): string {
  return ids.map((id) => names.channel(id) ?? 'a deleted place').join(', ');
}

/** People chosen to receive Apple device alerts. */
export function appleWords(rule: NotificationRule, names: Names): string {
  return (rule.apple_devices?.account_ids ?? []).map((id) => names.account?.(id) ?? 'a removed person').join(', ');
}

/** Whether the rule sends the end of an event too, to its channels or its Apple devices: the sheet's one switch. */
export const sendsEnd = (rule: NotificationRule): boolean =>
  Boolean(rule.send_end || (rule.apple_devices?.account_ids.length && rule.apple_devices.send_end));

function receiverWords(rule: NotificationRule, names: Names): string {
  const channels = channelsWords(rule.channel_ids, names);
  const people = appleWords(rule, names);
  const apple = people && `Apple devices for ${people}`;
  // Set apart through the API, each receiver says its own.
  if (channels && apple && Boolean(rule.send_end) !== Boolean(rule.apple_devices?.send_end)) {
    const both = (words: string, end: boolean | undefined) => (end ? `${words} (start and end)` : words);
    return `${both(channels, rule.send_end)}, ${both(apple, rule.apple_devices?.send_end)}`;
  }
  return [channels, apple, sendsEnd(rule) && 'at the start and end'].filter(Boolean).join(', ');
}

/** "People · Front porch, Side gate · 22:00 – 06:00 · to Phone, at most once every 5 minutes". */
export function ruleLine(rule: NotificationRule, names: Names): string {
  const events = eventsWords(rule, names.className);
  const parts = [rule.left_objects ? `${events}, left and removed objects` : events, camerasWords(rule.cameras ?? [], names)];
  if ((rule.zones ?? []).length) parts.push(zonesWords(rule.zones ?? [], names));
  const when = ruleWhen(rule);
  if (when !== 'away') parts.push((when === 'always' ? ALSO_WHEN_HOME : ONLY_WHEN_HOME).toLowerCase());
  if (rule.schedule) parts.push(atWords(rule.schedule, names));
  const to = `to ${receiverWords(rule, names)}`;
  parts.push(rule.cooldown_us > 0 ? `${to}, at most once every ${durationWords(rule.cooldown_us)}` : to);
  return parts.join(' · ');
}

/** One row of a rule's review: the fields it decides together, and each admin's whole choice for them in words. */
type ReviewRow = { readonly key: string; readonly title: string; readonly keys: readonly string[]; readonly theirs: string; readonly yours: string };

/**
 * The rows of a rule's review for the fields changed elsewhere (`changed`): fields that only
 * mean something together are one row, each side's complete choice, so picking across rows never makes a rule neither
 * admin wrote. Events are the kinds and classes together; Cameras and zones together, since a zone belongs to a camera.
 * A custom schedule shows its own intervals, so two different ones never read the same.
 */
export function ruleReviewRows(changed: readonly string[], theirs: NotificationRule, yours: NotificationRule, names: Names): ReviewRow[] {
  const place = (rule: NotificationRule) => ((rule.zones ?? []).length
    ? `${camerasWords(rule.cameras ?? [], names)}; ${zonesWords(rule.zones ?? [], names)}` : camerasWords(rule.cameras ?? [], names));
  const groups: readonly { readonly key: string; readonly title: string; readonly keys: readonly string[]; readonly words: (rule: NotificationRule) => string }[] = [
    { key: 'name', title: 'Name', keys: ['name'], words: (rule) => rule.name },
    { key: 'events', title: 'Events', keys: ['kinds', 'classes'], words: (rule) => eventsReviewWords(rule, names.className) },
    { key: 'left_objects', title: 'Left and removed objects', keys: ['left_objects'], words: (rule) => (rule.left_objects ? 'on' : 'off') },
    { key: 'where', title: 'Cameras and zones', keys: ['cameras', 'zones'], words: place },
    { key: 'modes', title: ALSO_WHEN_HOME, keys: ['modes'], words: (rule) => ({ always: 'on', away: 'off', home: ONLY_WHEN_HOME.toLowerCase() })[ruleWhen(rule)] },
    { key: 'schedule', title: 'Times', keys: ['schedule'], words: (rule) => scheduleWords(rule.schedule, names) },
    { key: 'channel_ids', title: 'To', keys: ['channel_ids', 'apple_devices', 'send_end'], words: (rule) => receiverWords(rule, names) },
    { key: 'cooldown_us', title: 'At most once every', keys: ['cooldown_us'], words: (rule) => (rule.cooldown_us === 0 ? 'every time' : durationWords(rule.cooldown_us)) },
  ];
  return groups.filter((group) => group.keys.some((key) => changed.includes(key)))
    .map((group) => ({ key: group.key, title: group.title, keys: group.keys, theirs: group.words(theirs), yours: group.words(yours) }));
}

/** A new rule: object events of any class on every camera, at any time but quiet at Home, to `channel`, every time. */
export function newRule(channel: string): NotificationRule {
  return { name: '', enabled: true, channel_ids: channel ? [channel] : [], send_end: false, cameras: [], classes: [], zones: [], kinds: [], left_objects: false, modes: alsoWhenHome(false), schedule: null, cooldown_us: 0 };
}

/** A rule's name as the server takes it: 1 to 64 characters once trimmed, without control characters. */
export function nameProblem(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return 'Give it a name.';
  if ([...trimmed].length > 64) return 'Use at most 64 characters.';
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f]/.test(trimmed)) return 'Use letters, numbers and punctuation only.';
  return null;
}

// --- Channels and deliveries ---------------------------------------------------------------------------------------

const KIND_LABELS = { email: 'Email', pushover: 'Pushover', ntfy: 'ntfy', webhook: 'Webhook', mqtt: 'MQTT' } satisfies Record<ChannelType, string>;

/** The server capability for sending to an MQTT broker. */
const MQTT_CAPABILITY = 'notifications.mqtt.v1';

/** The kinds this server can send through. */
export const channelKinds = (capabilities: readonly string[]) => (Object.keys(KIND_LABELS) as ChannelType[])
  .filter((value) => value !== 'mqtt' || capabilities.includes(MQTT_CAPABILITY))
  .map((value) => ({ value, label: KIND_LABELS[value] }));
/** A kind's name; one a newer server has and this page doesn't know is "Another kind". */
export const kindWords = (type: ChannelType) => KIND_LABELS[type] ?? 'Another kind';

/** The priorities offered in the Pushover pop-up; Emergency (2) is intentionally omitted. */
export const PUSHOVER_PRIORITIES: readonly { readonly value: number; readonly label: string }[] = [
  { value: -2, label: 'Lowest' },
  { value: -1, label: 'Low' },
  { value: 0, label: 'Normal' },
  { value: 1, label: 'High' },
];

/** "Webhook · Authorization header · signing secret set", "ntfy · token set". */
export function channelLine(channel: NotificationChannel): string {
  const parts = [kindWords(channel.type)];
  if (channel.header_names.length) parts.push(`${channel.header_names.join(', ')} ${channel.header_names.length > 1 ? 'headers' : 'header'}`);
  if (channel.signing_secret_set) parts.push('signing secret set');
  if (channel.token_set) parts.push('token set');
  if (channel.mqtt) parts.push(channel.mqtt.host, channel.mqtt.topic);
  return parts.join(' · ');
}

/** Errors that say nothing about whether the receiver answers: the delivery was cancelled or never tried. */
const NOT_ABOUT_RECEIVER = new Set(['channel_removed', 'channel_invalid', 'receiver_changed', 'start_not_delivered', 'queue_full']);

/**
 * Working or Failing, from the channel's latest delivery that reached for its receiver; `changed` when its receiver was
 * replaced and nothing has been tried since; null when there is nothing to go by.
 */
type ChannelStatus =
  | { readonly state: 'working' | 'failing'; readonly delivery: NotificationDelivery }
  | { readonly state: 'changed' }
  | null;

/**
 * A channel's status from its own latest delivery's outcome: the newest of
 * `deliveries` (the channel's own, newest first, as the server lists them) that was tried at least once and wasn't
 * cancelled; Working when it was delivered, Failing when it failed or is waiting to be tried again after a failed
 * attempt. `sinceUs` is when this client knew the receiver was replaced (server time): a delivery that finished before
 * it was for the old receiver and doesn't count, and with nothing tried since, the status is `changed`. One that finished
 * after it counts, even if it was queued before. One not finished yet (waiting to be tried again)
 * gives no time for its last attempt, so it counts once it was queued after the cutoff, or once it finishes.
 */
export function channelStatus(deliveries: readonly NotificationDelivery[], channel: string, sinceUs: number | null = null): ChannelStatus {
  for (const delivery of deliveries) {
    if (delivery.channel_id !== channel || delivery.attempts < 1) continue;
    if (sinceUs !== null && (delivery.finished_us ?? delivery.created_us) < sinceUs) continue;
    if (delivery.error && NOT_ABOUT_RECEIVER.has(delivery.error)) continue;
    if (delivery.state === 'delivered') return { state: 'working', delivery };
    if (delivery.state === 'failed' || delivery.error) return { state: 'failing', delivery };
  }
  return sinceUs === null ? null : { state: 'changed' };
}

/**
 * Notifications' attention: an amber dot while any of `channels` is failing, each from its own deliveries
 * (`byChannel`, null before the first read); no count.
 */
export function notificationsAttention(byChannel: ReadonlyMap<string, readonly NotificationDelivery[]> | null, channels: readonly string[],
  since: ReadonlyMap<string, number> = new Map()): Attention {
  if (!byChannel) return NO_ATTENTION;
  const failing = channels.some((id) => channelStatus(byChannel.get(id) ?? [], id, since.get(id) ?? null)?.state === 'failing');
  return failing ? { count: null, level: 'amber' } : NO_ATTENTION;
}

/** The public details that say a channel's receiver was replaced (its kind, header names and which secrets are set). */
export function receiverDetails(channel: NotificationChannel): string {
  return JSON.stringify([channel.type, channel.header_names, channel.signing_secret_set, channel.token_set, ...(channel.mqtt ? [channel.mqtt] : [])]);
}

/**
 * How long a Send Test's key may be asked about again: the server keeps a test's receipt for
 * 24 hours, after which the same key would send again, so Check Again stops an hour before that.
 */
export const TEST_KEY_MS = 23 * 60 * 60 * 1000;
export const testKeyUsable = (startedMs: number, nowMs: number) => nowMs - startedMs < TEST_KEY_MS;

/** Why a delivery or a test failed, in a person's words. */
export function failureWords(error: string | null | undefined, status?: number | null): string {
  switch (error) {
    case 'connect': return 'Couldn’t connect.';
    case 'timeout': return 'The receiver didn’t answer in time.';
    case 'tls': return 'Couldn’t establish a secure connection to the receiver.';
    case 'status': return status ? `The receiver answered ${status}.` : 'The receiver refused it.';
    case 'redirect': return 'The receiver answered with a redirect, which isn’t followed.';
    case 'too_large': return 'The receiver said it was too large.';
    case 'protocol': return 'The receiver’s answer couldn’t be read.';
    case 'auth': return status ? `The receiver refused the sign-in (${status}).` : 'The receiver refused the sign-in.';
    case 'not_encrypted': return 'Not sent: without encryption, the password only goes to an address in your home network. Turn on encryption.';
    case 'invalid': return 'The receiver refused it as invalid.';
    case 'expired': return 'Gave up after an hour.';
    case 'channel_removed': return 'Cancelled: the place it was going was deleted.';
    case 'channel_invalid': return 'The place it was going couldn’t be loaded.';
    case 'receiver_changed': return 'Cancelled: the receiver was replaced.';
    case 'start_not_delivered': return 'Not sent, because the start of the event wasn’t delivered.';
    case 'queue_full': return 'Not sent: too many notifications were waiting.';
    default: return error ? `Failed (${error}).` : 'Failed.';
  }
}

/** What a channel failing says under its row: why, then how hard the server tries. */
export const failingLine = (delivery: NotificationDelivery) =>
  `${failureWords(delivery.error, delivery.status)} Each notification is tried up to six times within an hour.`;

/** A delivery's state: "Delivered", "Failed after 6 attempts", "Trying again", "Waiting". */
export function deliveryState(delivery: NotificationDelivery): { readonly tone: 'good' | 'bad' | 'slow'; readonly text: string } {
  if (delivery.state === 'delivered') return { tone: 'good', text: delivery.picture === 'dropped' ? 'Delivered without its picture' : 'Delivered' };
  if (delivery.state === 'pending') return { tone: 'slow', text: delivery.attempts > 0 ? 'Trying again' : 'Waiting' };
  if (delivery.attempts > 1) return { tone: 'bad', text: `Failed after ${delivery.attempts} attempts` };
  return { tone: 'bad', text: failureWords(delivery.error, delivery.status).replace(/\.$/, '') };
}

// --- A receiver ----------------------------------------------------------------------------------------------------

/** What a person types for a receiver: every field of every kind, so switching kind keeps what was typed for each. */
export type ReceiverDraft = {
  type: ChannelType;
  email: EmailDraft;
  mqtt: MqttDraft;
  url: string;
  headers: { name: string; value: string }[];
  signingSecret: string;
  server: string;
  topic: string;
  token: string;
  applicationToken: string;
  userKey: string;
  device: string;
  priority: number;
};

/** An empty receiver of `type`; header names already set are offered again with their values empty. */
export function emptyReceiver(type: ChannelType, headerNames: readonly string[] = []): ReceiverDraft {
  return {
    type, email: emptyEmail(), mqtt: emptyMqtt(), url: '', headers: headerNames.map((name) => ({ name, value: '' })), signingSecret: '',
    server: '', topic: '', token: '',
    applicationToken: '', userKey: '', device: '', priority: 0,
  };
}

const RESERVED = ['host', 'content-length', 'content-type', 'user-agent', 'x-signature-256'];
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f]/;

function urlProblem(raw: string, what: string): string | null {
  const text = raw.trim();
  if (!text) return `Enter the ${what}.`;
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return `The ${what} isn’t a web address.`;
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return `The ${what} has to start with https:// or http://.`;
  if (url.username || url.password) return `The ${what} can’t hold a user name or password. Use a header or a token instead.`;
  if (!url.hostname) return `The ${what} needs a host.`;
  return null;
}

/** What is wrong with a receiver before it is sent, or null; the server checks again (422 invalid_value). */
export function receiverProblem(draft: ReceiverDraft, saved?: Pick<NotificationChannel, 'email' | 'mqtt'> | null): string | null {
  if (draft.type === 'email') return emailProblem(draft.email, saved?.email);
  if (draft.type === 'mqtt') return mqttProblem(draft.mqtt, saved?.mqtt);
  if (draft.type === 'webhook') {
    const url = urlProblem(draft.url, 'address');
    if (url) return url;
    const kept = draft.headers.filter((header) => header.value !== '');
    if (kept.length > 16) return 'Use at most 16 headers.';
    const seen = new Set<string>();
    for (const header of kept) {
      const name = header.name.trim();
      if (!name) return 'Give each header with a value a name.';
      if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(name)) return `“${name}” can’t be a header name.`;
      if (RESERVED.includes(name.toLowerCase())) return `The server sets ${name} itself.`;
      if (seen.has(name.toLowerCase())) return `${name} is there twice.`;
      seen.add(name.toLowerCase());
      if (CONTROL.test(header.value)) return `${name}’s value can’t hold tabs or line breaks.`;
    }
    if (CONTROL.test(draft.signingSecret)) return 'The signing secret can’t hold tabs or line breaks.';
    return null;
  }
  if (draft.type === 'pushover') {
    if (!draft.applicationToken) return 'Enter the application token.';
    if (draft.applicationToken.length > 128 || /[^\x21-\x7e]/.test(draft.applicationToken)) {
      return 'The application token can’t hold spaces, tabs, line breaks or non-ASCII characters.';
    }
    if (!draft.userKey) return 'Enter the user key.';
    if (draft.userKey.length > 128 || /[^\x21-\x7e]/.test(draft.userKey)) {
      return 'The user key can’t hold spaces, tabs, line breaks or non-ASCII characters.';
    }
    const device = draft.device.trim();
    if (device && !/^[A-Za-z0-9_-]{1,25}$/.test(device)) return 'The device name is 1 to 25 letters, digits, - or _.';
    if (!PUSHOVER_PRIORITIES.some((each) => each.value === draft.priority)) return 'Choose a priority from Lowest to High.';
    return null;
  }
  const server = urlProblem(draft.server, 'server');
  if (server) return server;
  if (!/^[A-Za-z0-9_-]{1,64}$/.test(draft.topic.trim())) return 'The topic is 1 to 64 letters, digits, - or _.';
  if (CONTROL.test(draft.token)) return 'The token can’t hold tabs or line breaks.';
  return null;
}

/** The settings a receiver sends: what was typed, without fields left empty. */
export function receiverSettings(draft: ReceiverDraft): ChannelSettings {
  if (draft.type === 'email') return { email: emailSettings(draft.email) };
  if (draft.type === 'mqtt') return { mqtt: mqttSettings(draft.mqtt) };
  if (draft.type === 'webhook') {
    const headers = draft.headers.filter((header) => header.value !== '').map((header) => ({ name: header.name.trim(), value: header.value }));
    return {
      url: draft.url.trim(),
      ...(headers.length ? { headers } : {}),
      ...(draft.signingSecret ? { signing_secret: draft.signingSecret } : {}),
    };
  }
  if (draft.type === 'pushover') {
    const device = draft.device.trim();
    return {
      application_token: draft.applicationToken,
      user_key: draft.userKey,
      ...(device ? { device } : {}),
      ...(draft.priority !== 0 ? { priority: draft.priority } : {}),
    };
  }
  return { server: draft.server.trim(), topic: draft.topic.trim(), ...(draft.token ? { token: draft.token } : {}) };
}

/**
 * What replacing `channel`'s receiver with `draft` clears: "The Authorization header and the signing secret are
 * set now. Left empty, they're cleared." Null when nothing set now is left empty.
 */
export function clearedWords(channel: NotificationChannel, draft: ReceiverDraft): string | null {
  const cleared: string[] = [];
  if (channel.type === 'webhook') {
    const given = new Set(draft.type === 'webhook'
      ? draft.headers.filter((header) => header.value !== '').map((header) => header.name.trim().toLowerCase()) : []);
    for (const name of channel.header_names) if (!given.has(name.toLowerCase())) cleared.push(`the ${name} header`);
    if (channel.signing_secret_set && (draft.type !== 'webhook' || !draft.signingSecret)) cleared.push('the signing secret');
  }
  if (channel.type === 'ntfy' && channel.token_set && (draft.type !== 'ntfy' || !draft.token)) cleared.push('the token');
  if (channel.type === 'pushover') {
    if (draft.type !== 'pushover' || !draft.applicationToken) cleared.push('the application token');
    if (draft.type !== 'pushover' || !draft.userKey) cleared.push('the user key');
  }
  if (channel.type === 'email' && draft.type !== 'email') cleared.push('the email credential');
  if (channel.mqtt?.password_set && draft.type !== 'mqtt') cleared.push('the password');
  if (!cleared.length) return null;
  return `${capital(namesText(cleared))} ${cleared.length === 1 ? 'is' : 'are'} set now. ${draft.type !== channel.type ? 'Changing the kind clears them.' : `Left empty, ${cleared.length === 1 ? 'it’s' : 'they’re'} cleared.`}`;
}
