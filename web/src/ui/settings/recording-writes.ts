// The Recording section's writes: one replace adapter for each kind of policy item
// (the defaults, a preset, a camera), a preset's create and delete, and Copy to Other Cameras. A change that may
// shorten retention goes through `retention.ts` instead of its PUT; every other change is the item's PUT.
import type { Camera, CopySettings, PutProfiles_for_Array_of_Setting, PutTemplate, Section, Template } from '../../lib/sw/api';
import type { Control, Result } from '../../lib/sw/control';
import { cameraPut, cameraTarget } from './camera-writes';
import { sameValue, type Item, type ReplaceAdapter } from './engine';
import { layersFor, policyFields, resolve, STREAMS, type Move, type Profiles, type Target } from './recording';
import { capital, namesText } from '../words';
import { RECORDING_KEYS, RETENTION_KEYS } from './camera-facts';

/** What the Recording writes need from the API client. */
export type RecordingClient = Pick<Control, 'defaults' | 'putDefaults' | 'template' | 'putTemplate' | 'deleteTemplate' | 'camera' | 'putCamera'
  | 'retentionPreview' | 'applyRetention' | 'copySettings'>;

const itemOf = <T>(result: Result<{ readonly version: number; readonly value: T }>): Result<Item<T>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

/** A preset's PUT: its name and its own values. */
export const presetPut = (preset: Template): PutTemplate => ({ name: preset.name, settings: preset.settings as PutProfiles_for_Array_of_Setting });

/**
 * The replace adapter for a target's item (4.6 Replace): the defaults (`/defaults`), a preset (`/templates/{id}`) or a
 * camera (`/cameras/{id}`, its whole writable value). Fields compare recording leaves by stream and key.
 */
export function policyAdapter<T = unknown>(client: RecordingClient, target: Target, mirrored: () => Item<T> | null): ReplaceAdapter<T> {
  return policyAdapterOf(client, target, mirrored as () => Item<unknown> | null) as unknown as ReplaceAdapter<T>;
}

function policyAdapterOf(client: RecordingClient, target: Target, mirrored: () => Item<unknown> | null): ReplaceAdapter<unknown> {
  const fields = policyFields(target);
  if (target.kind === 'defaults') {
    return {
      target: { key: 'defaults', href: '/settings/recording', pages: ['/settings/recording', '/settings/recording/streams'], setting: 'Recording defaults' },
      read: async (signal) => itemOf(await client.defaults(signal)),
      write: async (value, version, signal) => itemOf(await client.putDefaults(value as PutProfiles_for_Array_of_Setting, `"${version}"`, signal)),
      fields,
      mirrored,
    };
  }
  if (target.kind === 'preset') {
    return {
      target: { key: `template/${target.id}`, href: `/settings/recording/presets/${target.id}`,
        pages: ['/settings/recording', `/settings/recording/presets/${target.id}`, `/settings/recording/presets/${target.id}/streams`], setting: 'Recording preset',
        name: (mirrored()?.value as Template | undefined)?.name },
      read: async (signal) => itemOf(await client.template(target.id, signal)),
      write: async (value, version, signal) => itemOf(await client.putTemplate(target.id, presetPut(value as Template), { match: `"${version}"` }, signal)),
      remove: (version, signal) => client.deleteTemplate(target.id, `"${version}"`, signal),
      fields,
      mirrored,
    };
  }
  return {
    target: cameraTarget(target.id, (mirrored()?.value as Camera | undefined)?.name),
    read: async (signal) => itemOf(await client.camera(target.id, signal)),
    write: async (value, version, signal) => itemOf(await client.putCamera(target.id, cameraPut(value as Camera), { match: `"${version}"` }, signal)),
    fields,
    mirrored,
  };
}

/** A new preset's create (4.6 Create): `If-None-Match: *` with a new ID, its name and no values of its own yet. */
export function presetCreate(client: Pick<Control, 'template' | 'putTemplate'>, id: string, name: string) {
  const body: PutTemplate = { name, settings: { main: [], sub: [] } };
  return {
    target: { key: `template/${id}`, href: '/settings/recording', pages: ['/settings/recording', `/settings/recording/presets/${id}`], setting: 'New preset', name },
    confirms: (value: Template) => sameValue(presetPut(value), body),
    put: async (signal: AbortSignal) => itemOf(await client.putTemplate(id, body, { create: true }, signal)),
    read: async (signal?: AbortSignal) => itemOf(await client.template(id, signal)),
  };
}

/** The cameras that follow a preset, by name: Delete Preset… is refused while there are any. */
export function presetUsers(presetId: string, cameras: ReadonlyMap<string, Item<Camera>>): { readonly id: string; readonly name: string }[] {
  return [...cameras].filter(([, item]) => item.value.template_id === presetId).map(([id, item]) => ({ id, name: item.value.name }))
    .sort((a, b) => a.name.localeCompare(b.name));
}

/**
 * The Change Location sheet's title and words: each moved stream from its own location to its own
 * destination. One destination says the design's words, naming the drives the moved streams leave; streams going to
 * different places, or several cameras, get a line each. `single` is a camera's own page (the camera named in the title).
 */
export function moveSheet(moves: readonly Move[], single: boolean, cameraName: (id: string) => string, locationName: (id: unknown) => string): { readonly title: string; readonly text: readonly string[] } {
  const streams = moves.flatMap((move) => move.streams);
  const destinations = [...new Set(streams.map((each) => each.to))];
  const one = single && moves.length === 1;
  const restart = 'Recording restarts, leaving a short gap.';
  const origins = new Set(streams.map((each) => each.from));
  if (destinations.length === 1 && origins.size > 1) {
    // One destination, streams leaving from different drives: each says where it leaves from.
    const to = locationName(destinations[0]);
    const from = (move: Move) => move.streams.map((each) => `${each.stream} stream from ${locationName(each.from)}`).join(', ');
    if (one) {
      return {
        title: `Record ${cameraName(moves[0].cameraId)} to ${to}?`,
        text: [`${capital(from(moves[0]))}, to ${to}.`, `New footage goes there. Footage already recorded stays where it is and plays as before. ${restart}`],
      };
    }
    return {
      title: `Record ${moves.length === 1 ? 'a camera' : `${moves.length} cameras`} to ${to}?`,
      text: [
        ...moves.map((move) => {
          const name = cameraName(move.cameraId);
          if (new Set(move.streams.map((each) => each.from)).size > 1) return `${name}: ${from(move)}.`;
          const whose = move.streams.length === 1 ? `${name}’s ${move.streams[0].stream} stream` : name;
          return `${whose}: from ${locationName(move.streams[0].from)}.`;
        }),
        `New footage goes to ${to}. Footage already recorded stays where it is and plays as before. ${restart}`,
      ],
    };
  }
  if (destinations.length === 1) {
    const to = locationName(destinations[0]);
    const from = namesText([...new Set(streams.map((each) => locationName(each.from)))]);
    const whom = one
      ? `${cameraName(moves[0].cameraId)}${moves[0].streams.length === 1 ? `’s ${moves[0].streams[0].stream} stream` : ''}`
      : moves.length === 1 ? 'a camera' : `${moves.length} cameras`;
    return {
      title: `Record ${whom} to ${to}?`,
      text: [
        ...(one ? [] : [`${namesText(moves.map((move) => `${cameraName(move.cameraId)}${move.streams.length === 1 ? `’s ${move.streams[0].stream} stream` : ''}`))}.`]),
        `New footage goes there. Footage already on ${from} stays there and plays as before. ${restart}`,
      ],
    };
  }
  const lines = moves.flatMap((move) => {
    const name = cameraName(move.cameraId);
    const together = move.streams.length === 2 && move.streams[0].from === move.streams[1].from && move.streams[0].to === move.streams[1].to;
    if (together) return [`${one ? 'Both streams' : name}: from ${locationName(move.streams[0].from)} to ${locationName(move.streams[0].to)}.`];
    return move.streams.map((each) => `${one ? capital(`${each.stream} stream`) : `${name}’s ${each.stream} stream`}: from ${locationName(each.from)} to ${locationName(each.to)}.`);
  });
  return {
    title: `Record ${one ? cameraName(moves[0].cameraId) : moves.length === 1 ? 'a camera' : `${moves.length} cameras`} to new locations?`,
    text: [...lines, `New footage goes to each stream’s new location. Footage already recorded stays where it is and plays as before. ${restart}`],
  };
}

/** The policy keys each section of a copy copies, on both streams (the server's `copy::keys`). */
export const SECTION_KEYS: Readonly<Record<Section, readonly string[]>> = {
  recording: RECORDING_KEYS,
  retention: RETENTION_KEYS,
  video: ['codec', 'width', 'height', 'fps', 'bitrate_bps', 'bitrate_mode', 'quality', 'key_interval_frames', 'smart_codec', 'osd_clock', 'osd_title', 'time_server'],
  camera_events: [],
};

/**
 * What a copy does, to tell whether it changed between its request and a retry: the source's values in
 * each section copied as they resolve, each target's state, and with Recording each target's modes (what stops).
 */
export function copyEffect(sourceId: string, sections: readonly Section[], targets: readonly string[], values: {
  readonly defaults: Profiles | null;
  readonly presets: ReadonlyMap<string, Template>;
  readonly cameras: ReadonlyMap<string, Camera>;
}): string {
  const from = layersFor({ kind: 'camera', id: sourceId }, values);
  const copied = from ? [
    ...sections.flatMap((section) => SECTION_KEYS[section].flatMap((key) => STREAMS.map((stream) => resolve(from, stream, key).value ?? null))),
    ...(sections.includes('camera_events') ? [values.cameras.get(sourceId)?.camera_events ?? null] : []),
  ] : null;
  const to = targets.map((id) => {
    const layers = layersFor({ kind: 'camera', id }, values);
    return [values.cameras.get(id)?.state ?? null, sections.includes('recording') && layers ? STREAMS.map((stream) => resolve(layers, stream, 'mode').value ?? null) : null];
  });
  return JSON.stringify([copied, to]);
}

/** Copy's body: the sections, the source and every target with the versions the person's choice began from. */
export function copyBody(sourceId: string, sections: CopySettings['sections'], versions: ReadonlyMap<string, number>, targets: readonly string[]): CopySettings | null {
  const source = versions.get(sourceId);
  if (source === undefined || targets.some((id) => !versions.has(id))) return null;
  return {
    source: { camera_id: sourceId, version: source },
    targets: targets.map((id) => ({ camera_id: id, version: versions.get(id)! })),
    sections: [...sections],
  };
}
