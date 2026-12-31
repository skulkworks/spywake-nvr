// How Settings → Notifications writes through the save engine: one `ItemWriter` per
// rule and per channel, whose adapters are here, and the changes the page makes. A rule's switch is a single-field row
// (sent once more after a 412 that touched other fields); the rule sheet is a form (reviewed on any 412). A channel
// has two writes: Rename, which sends only the name and type (the server keeps the receiver), and Edit or Replace Receiver,
// which sends the receiver settings, is never sent again by itself and on any 412, or a version it didn't see, asks the
// person to look first. The engine holds only the details returned by the server. The adapter holds the submitted settings until the save
// settles.
import type { ChannelSettings, ChannelType, NotificationChannel, NotificationRule, PutNotificationChannel } from '../../lib/sw/api';
import { versionTag, type Control } from '../../lib/sw/control';
import { ItemWriter, type Baseline, type Change, type EngineContext, type FieldKey, type Item, type Progress, type ReplaceAdapter } from './engine';
import { pathField } from './fields';

/** A rule's fields the sheet edits; `enabled` belongs to the row's switch, so the two never review each other's changes. */
export const RULE_FIELDS: readonly FieldKey[] = ['name', 'channel_ids', 'apple_devices', 'send_end', 'cameras', 'classes', 'zones', 'kinds', 'left_objects', 'modes', 'schedule', 'cooldown_us'];

/** Reads one field of a rule for comparison; a switch left out counts as false, and no modes as always. */
export const ruleField = (value: NotificationRule, key: string): unknown =>
  key === 'left_objects' || key === 'send_end' ? Boolean(pathField(value, key)) : key === 'modes' ? value.modes ?? [] : pathField(value, key);

/** A channel as a writer holds it: only what the server shows. */
export type ChannelValue = NotificationChannel;

export function ruleAdapter(client: Control, id: string, mirrored: () => Item<NotificationRule> | null): ReplaceAdapter<NotificationRule> {
  return {
    target: { key: `notification-rule/${id}`, href: '/settings/notifications', setting: 'Notification rule', name: mirrored()?.value.name },
    read: (signal) => client.notificationRule(id, signal),
    write: (value, version, signal) => client.putNotificationRule(id, value, { match: versionTag(version) }, signal),
    remove: (version, signal) => client.deleteNotificationRule(id, versionTag(version), signal),
    fields: ruleField,
    mirrored,
  };
}

/** What a channel write sends: its name and type, and the whole receiver only when one is given. */
function channelBody(value: ChannelValue, settings?: ChannelSettings): PutNotificationChannel {
  return { name: value.name, type: value.type, ...(settings ? { settings } : {}) };
}

/** Rename and Delete: the public fields only, so the server keeps the receiver. */
export function channelAdapter(client: Control, id: string, mirrored: () => Item<NotificationChannel> | null): ReplaceAdapter<ChannelValue> {
  return {
    target: { key: `notification-channel/${id}`, href: '/settings/notifications', setting: 'Notification channel', name: mirrored()?.value.name },
    read: (signal) => client.notificationChannel(id, signal),
    write: (value, version, signal) => client.putNotificationChannel(id, channelBody(value), { match: versionTag(version) }, signal),
    remove: (version, signal) => client.deleteNotificationChannel(id, versionTag(version), signal),
    fields: (value, key) => pathField(value, key),
    mirrored,
  };
}

/** A receiver submission lives in the adapter until the accepted save settles. */
export function receiverWriter(client: Control, id: string, mirrored: () => Item<NotificationChannel> | null,
  context: EngineContext, known: Item<ChannelValue>) {
  let submitted: ChannelSettings | null = null;
  const writer = new ItemWriter<ChannelValue>({
    ...channelAdapter(client, id, mirrored),
    write: (value, version, signal) => {
      if (!submitted) return Promise.resolve({ ok: false, kind: 'protocol', message: 'No receiver was submitted.' });
      return client.putNotificationChannel(id, channelBody(value, submitted), { match: versionTag(version) }, signal);
    },
  }, context, known);

  return {
    writer,
    async replace(baseline: Baseline<ChannelValue>, type: ChannelType, settings: ChannelSettings, progress?: (step: Progress<ChannelValue>) => void) {
      submitted = settings;
      try {
        return await writer.save(baseline, receiverChange(type), progress);
      } finally {
        submitted = null;
      }
    },
  };
}

/** The rule's switch: saves at once. */
export const enabledChange = (on: boolean): Change<NotificationRule> => ({ fields: ['enabled'], apply: (value) => ({ ...value, enabled: on }) });

/** Rename: only the name; the server keeps the receiver. A form, so any 412 is reviewed. */
export const renameChange = (name: string): Change<ChannelValue> => ({
  fields: ['name'],
  review: true,
  apply: (value) => ({ ...value, name: name.trim() }),
});

/**
 * Replace Receiver, as the engine sees it: the kind, a public field (the receiver itself goes in `receiverWriter`). It
 * replaces write-only values, so it is never built on a version the person didn't see and never sent again after a 412.
 */
const receiverChange = (type: ChannelType): Change<ChannelValue> => ({ fields: ['type'], review: true, unverifiable: true, apply: (value) => ({ ...value, type }) });
