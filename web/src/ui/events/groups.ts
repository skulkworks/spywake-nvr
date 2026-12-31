// Grouped event rows ("Grouped rows"): incidents of one camera less than a minute apart are one row in the lists, with the whole span, the clip count, the classes of all of them and the best thumbnail among them. Incidents stay as the server makes them: this is the lists only, and the apps follow the same rule. Plain TypeScript, no Svelte or DOM.
//
// The rule, for the incidents that pass the list's filters:
// 1. Two incidents of the same camera are in one group when the later one's activity starts less than GROUP_GAP_US
//    after the activity of the group so far ends (the latest `activity_end_us` of its members; an open member's is its
//    latest activity). The activity times, not `start_us`/`end_us`: those carry the camera's pre-roll and post-roll,
//    so a rule on them would group differently on a camera with longer rolls, and the post-roll is the very merge gap
//    that split the incidents in the first place.
// 2. The chain goes on from incident to incident, but a group never starts a member more than GROUP_MAX_US after its
//    first member's activity started (the longest the server lets one incident run before it splits it), and never
//    crosses midnight in the server's zone (a row belongs to one day, so the day strip, the chosen days and the day
//    sections all agree on it).
// 3. Groups are made in activity order (`activity_start_us`, ties by ID), not by `start_us`: a pre-roll changed between
//    two incidents can put the later activity's padded start first, and a pass in that order would measure a negative
//    gap and join activities any distance apart. A new incident's activity starts after every earlier one's, so it
//    only ever joins its camera's newest group or starts a new one; an older page arriving adds to the oldest groups
//    (and, only where the camera's pre-roll changed at the page boundary, can reach the newer side of it).
//    The recorded `start_us` stays what a row shows and opens at: its first member's, the earliest activity.
import type { IncidentItem, SnapshotRef } from '../../lib/sw/api';
import type { EventClass } from '../timeline/events';
import { incidentDay, isLeftObjectKind, newestFirst } from './filter';

/** Incidents whose activities are less than this apart are one row: "about a minute". */
export const GROUP_GAP_US = 60_000_000;
/** A group's last member starts its activity less than this after its first member's: the server's own longest incident (30 min). */
export const GROUP_MAX_US = 30 * 60_000_000;

/** The order a group's members are ranked in for its headline and thumbnail: the class order of the lists' tags, then left objects, then plain motion. */
const GROUP_CLASS_RANK: Readonly<Record<EventClass, number>> = {
  person: 0,
  vehicle: 1,
  animal: 2,
  left_object: 3,
  camera: 4,
  unknown: 5,
  motion: 6,
};

type Open = {
  readonly members: IncidentItem[];
  readonly firstActivityUs: number;
  activityEndUs: number;
  day: string | null;
};

/** Activity order: `activity_start_us`, then ID. */
function byActivity(a: IncidentItem, b: IncidentItem): number {
  return a.activity_start_us - b.activity_start_us || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/**
 * Groups incidents (newest first, as the lists hold them, though any order gives the same groups) by the rule above. Returns the groups newest first by their first member's start (the time the row shows, so an incident joining a group never moves its row), each group's members in activity order. Every incident is in exactly one group.
 */
export function groupIncidents(items: readonly IncidentItem[], timeZone: string): IncidentItem[][] {
  const made: IncidentItem[][] = [];
  const current = new Map<string, Open>();
  const dayOf = (item: IncidentItem) => incidentDay(item, timeZone);
  for (const item of [...items].sort(byActivity)) {
    // Each left or removed object keeps its own row, label and cropped snapshot.
    if (isLeftObjectKind(item.kind)) {
      made.push([item]);
      continue;
    }
    const open = current.get(item.camera_id);
    if (
      open &&
      item.activity_start_us - open.activityEndUs < GROUP_GAP_US &&
      item.activity_start_us - open.firstActivityUs < GROUP_MAX_US &&
      (open.day ??= dayOf(open.members[0])) === dayOf(item)
    ) {
      open.members.push(item);
      open.activityEndUs = Math.max(open.activityEndUs, item.activity_end_us);
      continue;
    }
    const members = [item];
    made.push(members);
    current.set(item.camera_id, {
      members,
      firstActivityUs: item.activity_start_us,
      activityEndUs: item.activity_end_us,
      day: null,
    });
  }
  return made.sort((a, b) => newestFirst(a[0], b[0]));
}

/**
 * Members in rank order: the class that ranks highest (person, vehicle, animal, other, then plain motion), then one with a snapshot before one without, then one whose snapshot has a subject crop, then the longest activity, then the earliest. `classOf` gives a member's own top class.
 */
export function compareMembers(a: IncidentItem, b: IncidentItem, classOf: (item: IncidentItem) => EventClass): number {
  return GROUP_CLASS_RANK[classOf(a)] - GROUP_CLASS_RANK[classOf(b)] ||
    Number(b.snapshot != null) - Number(a.snapshot != null) ||
    Number(b.snapshot?.subject != null) - Number(a.snapshot?.subject != null) ||
    (b.activity_end_us - b.activity_start_us) - (a.activity_end_us - a.activity_start_us) ||
    a.start_us - b.start_us ||
    (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/** The member that names the row (its headline and symbol): the first in rank order. */
export function leadMember(members: readonly IncidentItem[], classOf: (item: IncidentItem) => EventClass): IncidentItem {
  let lead = members[0];
  for (let i = 1; i < members.length; i++) if (compareMembers(members[i], lead, classOf) < 0) lead = members[i];
  return lead;
}

/** The row's thumbnail: the snapshot of the first member in rank order that has one, or null when none has. */
export function groupSnapshot(members: readonly IncidentItem[], classOf: (item: IncidentItem) => EventClass): SnapshotRef | null {
  let best: IncidentItem | null = null;
  for (const member of members) {
    if (!member.snapshot) continue;
    if (best === null || compareMembers(member, best, classOf) < 0) best = member;
  }
  return best?.snapshot ?? null;
}
