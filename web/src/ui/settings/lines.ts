// What a Settings row says after a write: the amber line of a change made elsewhere,
// the red line of a refusal, and "Couldn't confirm the change." for an unclear outcome. Rows pass their own words for
// a value (`say`), so "14 days" or "Main and sub all the time" reads as the row shows it.
import type { ActionOutcome, Item, Outcome } from './engine';

/** A line under a row: its tone, its words, and the action it offers. */
export type RowLine = {
  readonly tone: 'slow' | 'bad' | 'info';
  readonly text: string;
  /** The link or button on the line: "Change to 14 Days" or "Try Again". */
  readonly action?: { readonly label: string; readonly kind: 'change-to' | 'try-again' | 'review' | 'check-again' };
};

export const SAVING = 'Saving…';
export const UNCONFIRMED = 'Couldn’t confirm the change.';
const DELETED = 'Deleted.';
export const DELETED_ELSEWHERE = 'Already deleted on another device.';
export const CHANGED_WHILE_EDITING = 'Changed on another device while you were editing.';
/** A confirmed change whose figures moved because what it inherits from changed: asked again, nothing sent. */
const FIGURES_CHANGED = 'What this change does is different now, because a setting it follows changed. Check it again.';
/** A confirmed change whose figures couldn't be read again before sending: nothing sent. */
export const FIGURES_UNCHECKED = 'Couldn’t check what this changes.';
/** An action whose first send the server is still carrying out (its key kept for asking again). */
export const STILL_RUNNING = 'The server is still doing this.';
export const NOT_ANSWERING = 'Can’t reach the server.';
export const NOT_ANSWERING_DETAIL = 'Settings can’t be changed until it answers.';
/** This device's line after a demotion, and for a viewer who followed an admin's link to Settings. */
export const DEMOTED = 'You can’t change this server’s settings any more.';
export const VIEWER_ONLY = 'Only an admin of this server can change its settings.';

/** The server's reasons the client knows. `in_use` and `images_offline` take the section's own words when it has them. */
export const REFUSALS: Readonly<Record<string, string>> = {
  in_use: 'Cameras record here. Move them to another location first.',
  removal_in_progress: 'Footage of a camera being removed is still being deleted here.',
  last_admin: 'Someone has to stay an admin of this server.',
  images_offline: 'The images folder isn’t available. Move it on the server’s computer with the command below.',
};

/**
 * Each reason a refused zone, mask, storage location or camera can carry (docs/api.md "Refusal reasons"), in one
 * sentence that reads after "The server didn’t accept this zone." or "… this location.". An unknown reason has none:
 * the line the page had before says it.
 */
export const REASONS: Readonly<Record<string, string>> = {
  out_of_range: 'A point of the outline is outside the picture.',
  too_few_points: 'The outline needs at least 3 different points.',
  too_many_points: 'The outline has more than 64 points.',
  crossing_edges: 'Two edges of the outline cross or touch. Move a point so they don’t.',
  too_small: 'The outline is too small to cover anything.',
  name_empty: 'It needs a name.',
  name_too_long: 'Its name is too long.',
  name_unprintable: 'Its name has an invisible or control character in it.',
  name_taken: 'Another one on this camera already has this name.',
  unknown_camera: 'Its camera isn’t on the server any more.',
  camera_changed: 'It can’t move to another camera.',
  too_many_areas: 'This camera already has as many as it can have, 32.',
  unknown_class: 'One of the chosen kinds of object isn’t one the server knows.',
  duplicate_class: 'A kind of object is chosen twice.',
  not_absolute: 'The folder has to be a full path, starting with /.',
  folder_not_plain: 'The folder’s path has to be written plainly, without . or .. or a doubled or trailing /.',
  folder_too_shallow: 'The folder has to be at least two folders deep, like /Volumes/Footage or /mnt/footage.',
  system_folder: 'The folder is inside one of the computer’s system folders.',
  folder_missing: 'There’s no folder at this path on the server’s computer.',
  folder_link: 'The path goes through a link. Give the folder’s real path.',
  not_a_folder: 'This path is a file, not a folder.',
  folder_no_access: 'The server isn’t allowed to open this folder.',
  folder_not_writable: 'The server can’t write to this folder, or its drive is read-only.',
  volume_not_mounted: 'The drive this folder belongs on isn’t connected.',
  folder_not_empty: 'The folder has something in it. Choose an empty folder, or one this server used before.',
  folder_other_location: 'This folder belongs to another location.',
  markers_missing: 'The folder no longer has this location’s markers. It may be a different drive at the same path.',
  markers_damaged: 'One of this location’s markers in the folder is damaged.',
  drive_full: 'Its drive is full.',
  folder_io_error: 'Its drive answered with an error.',
  folder_taken: 'Another location already uses this folder.',
  same_drive: 'The folder is on the same disk as the recordings or the server’s own data. Copies on it would be lost with them.',
  folder_not_answering: 'The disk doesn’t answer. If the server’s computer is asking whether Spywake Server may use it, allow that, then try again.',
  purpose_taken: 'The server already has a location for this.',
  needs_video: 'This can’t be told from what was stored. Look at the day’s video again to try it.',
  no_video: 'No video of that day was kept. Choose another day.',
  no_model: 'The server has no detector model to look with. Choose one under Detection first.',
  confidence_order: 'The confidence to start a box can’t be below the minimum confidence.',
  template_missing: 'Its template isn’t one the server has.',
  login_missing: 'Its login isn’t one of the server’s saved logins.',
  stream_address: 'A stream address isn’t an rtsp:// address with a host.',
  stream_login: 'A stream address holds a user name or password. Choose the login instead.',
  stream_query: 'A stream address has a query parameter the server doesn’t take.',
  management_driver: 'Its management type is neither ONVIF nor Dahua.',
  management_address: 'The management address isn’t an http:// or https:// address with a host.',
  management_login: 'The management address holds a user name or password. Choose the login instead.',
  management_query: 'The management address has a query parameter the server doesn’t take.',
  setting_invalid: 'One of its own video or recording settings isn’t valid.',
  time_server_differs: 'Its main and sub streams would set different time servers.',
};

/** A refusal's reason in words, or null for one the page doesn't know. */
export function reasonWords(reason: string | null | undefined): string | null {
  return reason && Object.hasOwn(REASONS, reason) ? REASONS[reason] : null;
}

/**
 * The zones editor's line for a refused zone or mask: the reason in words, or, for a reason the page
 * doesn't know, the server's message with what to check.
 */
export function areaRefusal(noun: string, refused: { readonly message: string; readonly reason?: string }): string {
  const words = reasonWords(refused.reason);
  if (words) return `The server didn’t accept this ${noun}. ${words}`;
  return `The server didn’t accept this ${noun} (${refused.message.replace(/\.$/, '')}). Check its name and outline, then save again.`;
}

/**
 * A value as a button says it: "main and sub all the time" is "Main And Sub All The Time". A unit after a number keeps
 * its case: "14 days", "9 s", "1.5 Mbit/s".
 */
export function titleCase(text: string): string {
  return text.replace(/(^|\s)(\p{Ll})/gu, (match: string, space: string, letter: string, at: number) =>
    /\d[\d.,]*$/.test(text.slice(0, at)) ? match : space + letter.toUpperCase());
}

/** "Trying again in 4 s." while the mirror waits to retry; "Trying again…" while it tries. */
export function retryText(retryAt: number | null, now: number): string {
  if (retryAt === null) return 'Trying again…';
  const seconds = Math.ceil((retryAt - now) / 1000);
  return seconds > 0 ? `Trying again in ${seconds} s.` : 'Trying again…';
}

/**
 * The line a write leaves under its row, or null when it leaves none (saved, or not sent while offline: the banner
 * says that). `shown` is the value the row shows now; `say` gives a value's words; `words` overrides a refusal's.
 */
export function outcomeLine<T>(outcome: Outcome<T>, options: {
  readonly say: (value: T) => string;
  readonly shown: T;
  readonly words?: Readonly<Record<string, string>>;
}): RowLine | null {
  const { say } = options;
  switch (outcome.kind) {
    case 'saved':
    case 'offline':
    case 'forbidden':
    case 'stopped':
      return null;
    case 'deleted':
      return { tone: 'info', text: DELETED };
    case 'review':
      return { tone: 'slow', text: CHANGED_WHILE_EDITING, action: { label: 'Review Changes', kind: 'review' } };
    case 'reconfirm':
      return { tone: 'slow', text: outcome.impact === null ? FIGURES_UNCHECKED : FIGURES_CHANGED, action: { label: 'Check Again', kind: 'check-again' } };
    case 'conflict': {
      const mine = say(outcome.wanted);
      if (!outcome.current) {
        return { tone: 'slow', text: `Changed on another device a moment ago, so your change to ${mine} wasn’t made.` };
      }
      const theirs = say(outcome.current.value);
      return {
        tone: 'slow',
        text: `Changed on another device a moment ago, to ${theirs}, so your change to ${mine} wasn’t made.`,
        action: { label: `Change to ${titleCase(mine)}`, kind: 'change-to' },
      };
    }
    case 'gone':
      return { tone: 'slow', text: DELETED_ELSEWHERE };
    case 'refused': {
      const reason = options.words?.[outcome.code] ?? REFUSALS[outcome.code];
      if (reason) return { tone: 'bad', text: reason };
      return {
        tone: 'bad',
        text: `The server didn’t accept this change, so this is still ${say(options.shown)}.`,
        action: { label: 'Try Again', kind: 'try-again' },
      };
    }
    case 'unclear':
      return { tone: 'bad', text: unclearText(outcome.observed, (item) => say(item.value)) };
  }
}

/** "Couldn't confirm the change." and, once the item could be read, what the server has: never who made it. */
export function unclearText<T>(observed: Item<T> | 'gone' | null, say: (item: Item<T>) => string): string {
  if (observed === null) return UNCONFIRMED;
  if (observed === 'gone') return `${UNCONFIRMED} It isn’t on the server now.`;
  return `${UNCONFIRMED} The server now has ${say(observed)}.`;
}

/** The line an action leaves: the same words, from what the server has or replayed. */
export function actionLine<R>(outcome: ActionOutcome<R>, say: (value: R) => string): RowLine | null {
  switch (outcome.kind) {
    case 'done':
    case 'exists':
    case 'offline':
    case 'forbidden':
    case 'stopped':
      return null;
    case 'pending':
      return { tone: 'slow', text: STILL_RUNNING };
    case 'gone':
      return { tone: 'slow', text: DELETED_ELSEWHERE };
    case 'already-issued':
      return { tone: 'slow', text: 'This was issued already, and its secret can’t be shown again. Revoke it and issue another.' };
    case 'refused':
      return { tone: 'bad', text: REFUSALS[outcome.code] ?? `The server didn’t accept this: ${outcome.message.replace(/\.$/, '')}.` };
    case 'unclear': {
      const observed = outcome.observed;
      if (observed === null) return { tone: 'bad', text: UNCONFIRMED };
      if (observed === 'gone') return { tone: 'bad', text: `${UNCONFIRMED} It isn’t on the server now.` };
      return { tone: 'bad', text: `${UNCONFIRMED} The server now has ${say(observed)}.` };
    }
  }
}
