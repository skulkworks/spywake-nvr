// An MQTT receiver in the sheet: what a person types, what is wrong with it, and what is sent (docs/mqtt.md).
import type { MqttSettings, MqttView } from '../../lib/sw/api';

/** The broker's usual ports, without and with encryption. */
const PORT = 1883;
const TLS_PORT = 8883;

export type MqttDraft = {
  host: string;
  port: number | undefined;
  tls: boolean;
  username: string;
  password: string;
  topic: string;
  pictureTopic: string;
  keepPicture: boolean;
};

/** Ready for a broker at home: only its address and, usually, a login are missing. */
export function emptyMqtt(): MqttDraft {
  return {
    host: '', port: PORT, tls: false, username: '', password: '',
    topic: 'cameras/alerts', pictureTopic: 'cameras/alerts/picture', keepPicture: false,
  };
}

export function editMqtt(saved: MqttView): MqttDraft {
  return {
    host: saved.host, port: saved.port, tls: saved.tls, username: saved.username ?? '', password: '',
    topic: saved.topic, pictureTopic: saved.picture_topic ?? '', keepPicture: saved.keep_picture,
  };
}

/** Encryption on or off, with the port following while it is the usual one. */
export function withTls(draft: MqttDraft, tls: boolean): MqttDraft {
  return { ...draft, tls, port: draft.port === (tls ? PORT : TLS_PORT) ? (tls ? TLS_PORT : PORT) : draft.port };
}

/** Whether the server keeps the saved password when none is typed, as it decides (keep_mqtt_password). */
export function keepsMqttPassword(draft: MqttDraft, saved?: MqttView | null): boolean {
  return !!saved?.password_set && saved.host === draft.host.trim() && saved.port === draft.port
    && (saved.username ?? '') === draft.username.trim() && (draft.tls || !saved.tls);
}

export function mqttDetails(saved: MqttView): [string, string][] {
  return [
    ['Broker', `${saved.host}:${saved.port}`],
    ['Encryption', saved.tls ? 'On' : 'Off'],
    ['User name', saved.username ?? 'None'],
    ['Password', saved.password_set ? 'Set' : 'Not set'],
    ['Topic', saved.topic],
    ['Picture topic', saved.picture_topic ?? 'None'],
    ...(saved.picture_topic ? [['Last picture', saved.keep_picture ? 'Kept on the broker' : 'Not kept'] as [string, string]] : []),
  ];
}

function topicProblem(topic: string, what: string): string | null {
  if (/[#+]/.test(topic)) return `The ${what} can’t hold # or +.`;
  if (topic.startsWith('$')) return `The ${what} can’t start with $.`;
  if (topic.startsWith('/') || topic.endsWith('/') || topic.includes('//')) return `The ${what} needs a name between each /, and none at its start or end.`;
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f]/.test(topic) || new TextEncoder().encode(topic).length > 255) return `The ${what} is too long or holds a character that can’t be sent.`;
  return null;
}

export function mqttProblem(draft: MqttDraft, saved?: MqttView | null): string | null {
  const host = draft.host.trim();
  if (!host) return 'Enter the broker’s address.';
  if (/[\s/@]/.test(host) || /^[^:]+:\d+$/.test(host)) return 'Enter only the broker’s name or IP address, without mqtt:// or a port.';
  if (!draft.port || !Number.isInteger(draft.port) || draft.port < 1 || draft.port > 65535) return 'Enter a port from 1 to 65535.';
  const username = draft.username.trim();
  if (draft.password && !username) return 'Enter the user name that goes with the password.';
  if (username && !draft.password && saved?.password_set && !keepsMqttPassword(draft, saved)) return 'Enter the password again: the broker or its login changed.';
  const topic = draft.topic.trim();
  if (!topic) return 'Enter the topic.';
  const picture = draft.pictureTopic.trim();
  if (picture && picture === topic) return 'The picture needs a topic of its own.';
  return topicProblem(topic, 'topic') ?? (picture ? topicProblem(picture, 'picture topic') : null);
}

export function mqttSettings(draft: MqttDraft): MqttSettings {
  const username = draft.username.trim();
  const picture = draft.pictureTopic.trim();
  return {
    host: draft.host.trim(), port: draft.port ?? 0, tls: draft.tls,
    ...(username ? { username } : {}), ...(draft.password ? { password: draft.password } : {}),
    topic: draft.topic.trim(), ...(picture ? { picture_topic: picture } : {}), keep_picture: !!picture && draft.keepPicture,
  };
}
