<!--
  Zones and masks on a camera's page, shown with analysis.v1: the camera's still with its
  zones drawn in colour and its masks hatched, the list beside it (name, the classes a zone names or what a mask
  leaves out) and Delete on each, which asks first and then deletes with If-Match of the version shown (4.6 Delete). A
  Disabled camera has no picture: the zones are drawn on an empty frame with "No picture while the camera is
  disabled.", and the list and Delete still work. Add Zone… and Add Mask… (unavailable at 32 of a kind, saying why) and
  each name in the list open the editor (`AreaEditor`) in a sheet of its own scope.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import type { Mask, Point, Zone } from '../../lib/sw/api';
  import type { Result } from '../../lib/sw/control';
  import { OUTLINE_KEY, outlineFrom } from '../area-search';
  import { currentRoute, formatRoute, replace } from '../router';
  import AreaEditor, { type Listed } from './AreaEditor.svelte';
  import { areaOf, type AreaKind } from './area-writes';
  import { MAX_PER_CAMERA } from './polygon';
  import type { Scope } from './scope';
  import { classNames } from '../tile-activity';
  import { useSession } from '../session-context';
  import CameraStill from './CameraStill.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { areaTarget } from './area-writes';
  import { ItemWriter, type EngineContext, type Item } from './engine';
  import { pathField } from './fields';
  import { DELETED_ELSEWHERE, outcomeLine, type RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import { TRIALS_CAPABILITY } from './try-day';

  let { cameraId, disabled, zones, masks, context, sheetScope }: {
    /** The camera page's engine context (its scope): a delete still out when the page goes is never sent. */
    context: EngineContext;
    /** A new scope inside the camera page's, for the editor's sheet: it ends when the sheet or the page goes. */
    sheetScope: () => Scope;
    cameraId: string;
    disabled: boolean;
    zones: readonly { readonly id: string; readonly version: number; readonly value: Zone }[];
    masks: readonly { readonly id: string; readonly version: number; readonly value: Mask }[];
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder } = session;
  const names = $derived(classNames($recorder?.info.classes));
  /** Zone colours in turn: orange, off-white, teal, blue, then again. */
  const COLOURS = ['#FF7400', '#F2F1EE', '#3FA9A4', '#4F86C6', '#D9A441', '#B07CC6'];

  const points = (polygon: readonly Point[]) => polygon.map((point) => `${point.x},${point.y}`).join(' ');
  const zoneWhat = (zone: Zone) => {
    const classes = zone.classes ?? [];
    const base = !classes.length
      ? 'zone · everything'
      : `zone · ${classes.map((code) => (names.get(code) ?? `class ${code}`).toLocaleLowerCase('en-GB')).join(', ')}`;
    return zone.left_objects ? `${base} · left objects` : base;
  };
  const maskWhat = (mask: Mask) => (mask.applies_to === 'motion' ? 'mask · motion' : 'mask · motion and detection');

  type AreaRow = { readonly kind: 'zone' | 'mask'; readonly id: string; readonly version: number; readonly name: string; readonly value: Zone | Mask };
  let deleting = $state.raw<AreaRow | null>(null);
  let busy = $state(false);
  let lines = $state.raw<ReadonlyMap<string, Line>>(new Map());

  function setLine(id: string, line: Line | null) {
    const next = new Map(lines);
    if (line) next.set(id, line);
    else next.delete(id);
    lines = next;
  }

  async function remove() {
    const shape = deleting;
    if (!shape || busy || !settings.canWrite()) return;
    busy = true;
    const read = async (signal?: AbortSignal): Promise<Result<Item<unknown>>> => {
      const result = shape.kind === 'zone' ? await session.client.zone(shape.id, signal) : await session.client.mask(shape.id, signal);
      return result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;
    };
    const writer = new ItemWriter<unknown>({
      target: areaTarget(shape.kind, shape.id, cameraId, shape.name),
      read,
      write: async () => ({ ok: false, kind: 'protocol', message: 'Not written here.' }),
      remove: (version, signal) => (shape.kind === 'zone'
        ? session.client.deleteZone(shape.id, `"${version}"`, signal)
        : session.client.deleteMask(shape.id, `"${version}"`, signal)),
      fields: pathField,
    }, context, { version: shape.version, value: shape.value });
    const outcome = await writer.remove({ version: shape.version, value: shape.value });
    busy = false;
    deleting = null;
    if (outcome.kind === 'deleted' || outcome.kind === 'stopped' || outcome.kind === 'forbidden') {
      setLine(shape.id, null);
    } else if (outcome.kind === 'gone') {
      setLine(shape.id, { tone: 'slow', text: DELETED_ELSEWHERE });
    } else if (outcome.kind === 'conflict') {
      setLine(shape.id, { tone: 'slow', text: `Changed on another device a moment ago, so it wasn’t deleted. Check it and delete it again if you still want to.` });
    } else {
      setLine(shape.id, outcomeLine(outcome, { say: () => shape.name, shown: null }));
    }
  }

  /** The editor's sheet, when open: a new zone or mask (`id` null), or one from the list. */
  let editor = $state.raw<{ readonly kind: AreaKind; readonly id: string | null; readonly outline?: readonly Point[]; readonly scope: Scope } | null>(null);
  // As the editor compares them: a zone without classes has none (any), so opening it changes nothing.
  const areas = $derived<Listed[]>([
    ...zones.map((zone) => ({ kind: 'zone' as const, id: zone.id, version: zone.version, value: areaOf('zone', zone.value) })),
    ...masks.map((mask) => ({ kind: 'mask' as const, id: mask.id, version: mask.version, value: areaOf('mask', mask.value) })),
  ]);
  const zonesFull = $derived(zones.length >= MAX_PER_CAMERA);
  const masksFull = $derived(masks.length >= MAX_PER_CAMERA);
  function edit(kind: AreaKind, id: string | null, outline?: readonly Point[]) {
    if (!settings.canWrite() || editor) return;
    if (id === null && (kind === 'zone' ? zonesFull : masksFull)) return;
    editor = { kind, id, outline, scope: sheetScope() };
  }
  function closeEditor() {
    editor?.scope.end();
    editor = null;
  }

  // Save as Zone, here or in an app, comes with the outline in the address. It is taken out of there at once, so going
  // back or loading the page again doesn't open the editor a second time.
  onMount(() => {
    const route = currentRoute();
    if (route.screen !== 'settings') return;
    const outline = route.extra?.find(([key]) => key === OUTLINE_KEY)?.[1];
    if (outline === undefined) return;
    replace(formatRoute({ ...route, extra: route.extra!.filter(([key]) => key !== OUTLINE_KEY) }));
    const points = outlineFrom(outline);
    if (points) edit('zone', null, points);
  });

  // A line goes once its zone or mask has left the list (deleted here or elsewhere) or changed.
  $effect(() => {
    const present = new Set([...zones.map((zone) => zone.id), ...masks.map((mask) => mask.id)]);
    if ([...lines.keys()].some((id) => !present.has(id) && lines.get(id)?.text !== DELETED_ELSEWHERE)) {
      lines = new Map([...lines].filter(([id, line]) => present.has(id) || line.text === DELETED_ELSEWHERE));
    }
  });
</script>

<SettingsGroup title="Zones and masks" name="zones">
  {#snippet action()}
    <span class="adds">
      <button type="button" class="link sw-link" disabled={zonesFull} onclick={() => edit('zone', null)} data-add-zone>Add Zone…</button>
      <button type="button" class="link sw-link" disabled={masksFull} onclick={() => edit('mask', null)} data-add-mask>Add Mask…</button>
    </span>
  {/snippet}
  <div class="zones" data-settings-row="zones">
    <div class="picture" data-zones-picture>
      <CameraStill {cameraId} {disabled} whole every={10_000} empty={disabled ? 'No picture while the camera is disabled.' : null}>
        <svg viewBox="0 0 1 1" preserveAspectRatio="none" aria-hidden="true" data-zones-drawn>
          <defs>
            <pattern id="mask-hatch-{cameraId}" width="0.025" height="0.025" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <rect width="0.01" height="0.025" fill="rgba(214, 69, 69, 0.4)" />
            </pattern>
          </defs>
          {#each masks as mask (mask.id)}
            <polygon points={points(mask.value.polygon)} fill="url(#mask-hatch-{cameraId})" stroke="#D64545" stroke-width="2" vector-effect="non-scaling-stroke" data-mask-shape={mask.id} />
          {/each}
          {#each zones as zone, index (zone.id)}
            {@const colour = COLOURS[index % COLOURS.length]}
            <polygon points={points(zone.value.polygon)} fill={colour} fill-opacity="0.16" stroke={colour} stroke-width="2" vector-effect="non-scaling-stroke" data-zone-shape={zone.id} />
          {/each}
        </svg>
      </CameraStill>
    </div>
    <div class="key">
      {#if !zones.length && !masks.length}
        <p class="none" data-zones-none>No zones or masks on this camera.</p>
      {/if}
      <ul>
        {#each zones as zone, index (zone.id)}
          <li data-zone={zone.id}>
            <span class="swatch" data-colour={index % COLOURS.length}></span>
            <span class="what"><button type="button" class="name sw-link" aria-label="Edit the zone {zone.value.name}" onclick={() => edit('zone', zone.id)} data-edit-zone={zone.id}><b>{zone.value.name}</b></button> <span class="kind">· {zoneWhat(zone.value)}</span></span>
            <button type="button" class="delete" data-delete-zone={zone.id} aria-label="Delete the zone {zone.value.name}"
              onclick={() => { deleting = { kind: 'zone', id: zone.id, version: zone.version, name: zone.value.name, value: zone.value }; }}>Delete…</button>
            {#if lines.get(zone.id)}<RowLine line={lines.get(zone.id)!} />{/if}
          </li>
        {/each}
        {#each masks as mask (mask.id)}
          <li data-mask={mask.id}>
            <span class="swatch hatch"></span>
            <span class="what"><button type="button" class="name sw-link" aria-label="Edit the mask {mask.value.name}" onclick={() => edit('mask', mask.id)} data-edit-mask={mask.id}><b>{mask.value.name}</b></button> <span class="kind">· {maskWhat(mask.value)}</span></span>
            <button type="button" class="delete" data-delete-mask={mask.id} aria-label="Delete the mask {mask.value.name}"
              onclick={() => { deleting = { kind: 'mask', id: mask.id, version: mask.version, name: mask.value.name, value: mask.value }; }}>Delete…</button>
            {#if lines.get(mask.id)}<RowLine line={lines.get(mask.id)!} />{/if}
          </li>
        {/each}
      </ul>
      {#each [...lines].filter(([id]) => !zones.some((zone) => zone.id === id) && !masks.some((mask) => mask.id === id)) as [id, line] (id)}
        <RowLine {line} />
      {/each}
      <p class="about">Zones name where an event happened, for filters and rules. Masks leave a part of the picture out. Choose a name to change its outline.</p>
    </div>
  </div>
  {#if zonesFull || masksFull}
    <p class="limit" data-zones-limit>
      {#if zonesFull && masksFull}This camera has {MAX_PER_CAMERA} zones and {MAX_PER_CAMERA} masks, the most it can have. Delete one to add another.
      {:else if zonesFull}This camera has {MAX_PER_CAMERA} zones, the most it can have. Delete one to add another.
      {:else}This camera has {MAX_PER_CAMERA} masks, the most it can have. Delete one to add another.{/if}
    </p>
  {/if}
</SettingsGroup>

{#if editor}
  {#key editor}
    <AreaEditor kind={editor.kind} id={editor.id} outline={editor.outline} {cameraId} cameraDisabled={disabled} {areas} scope={editor.scope} onclose={closeEditor} />
  {/key}
{/if}

{#if deleting}
  {@const shape = deleting}
  <ConfirmSheet title={`Delete the ${shape.kind} “${shape.name}”?`} confirm={shape.kind === 'zone' ? 'Delete Zone' : 'Delete Mask'} danger {busy}
    name="delete-{shape.kind}" onconfirm={remove} oncancel={() => { if (!busy) deleting = null; }}>
    {#if shape.kind === 'zone'}
      <p>Notification rules and the events filters that name it stop matching it. Events found in it keep their place.</p>
    {:else}
      <p>That part of the picture is looked at again from now on.{$recorder?.info.capabilities.includes(TRIALS_CAPABILITY) ? ' To see first what that would find, edit the mask, make it smaller and try it on yesterday.' : ''}</p>
    {/if}
    <p>This can’t be undone.</p>
  </ConfirmSheet>
{/if}

<style>
  .zones {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--sw-6) var(--sw-7);
    padding: 14px var(--sw-6);
  }

  .picture {
    flex: 1 1 320px;
    max-width: 380px;
    border-radius: var(--sw-r-tile);
    /* A tall picture (9:16) stays beside the list. */
    --still-max-height: 340px;
  }

  svg {
    display: block;
    width: 100%;
    height: 100%;
  }

  .key {
    flex: 1 1 220px;
    min-width: 0;
    font-size: var(--sw-size-small);
  }

  ul {
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
    margin: 0;
    padding: 0;
    list-style: none;
  }

  li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-2) var(--sw-4);
  }

  li > :global(.line) {
    flex-basis: 100%;
    margin-top: 0;
  }

  .swatch {
    flex: none;
    width: 12px;
    height: 12px;
    border-radius: 3px;
  }

  .swatch[data-colour="0"] { background: #FF7400; }
  .swatch[data-colour="1"] { background: #F2F1EE; }
  .swatch[data-colour="2"] { background: #3FA9A4; }
  .swatch[data-colour="3"] { background: #4F86C6; }
  .swatch[data-colour="4"] { background: #D9A441; }
  .swatch[data-colour="5"] { background: #B07CC6; }

  .swatch.hatch {
    background: repeating-linear-gradient(45deg, #D64545 0 3px, transparent 3px 6px);
    box-shadow: inset 0 0 0 1px #D64545;
  }

  .what {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  b {
    font-weight: var(--sw-weight-semibold);
  }

  .kind {
    color: var(--sw-text-2);
  }

  .delete {
    min-height: 28px;
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: 6px;
    background: none;
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-caption);
    cursor: pointer;
  }

  .delete:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .none,
  .about {
    margin: 0 0 var(--sw-4);
    color: var(--sw-text-2);
  }

  .about {
    margin: var(--sw-5) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.5;
    color: var(--sw-text-3);
  }

  .limit {
    margin: 0;
    padding: 12px var(--sw-6);
    border-top: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-small);
    color: var(--sw-slow);
  }

  .adds {
    display: inline-flex;
    gap: var(--sw-5);
  }

  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  .link:disabled {
    opacity: 0.5;
    cursor: default;
  }

  /* Finger-sized on a phone, as Connection's Edit… is. */
  @media (max-width: 699px), (pointer: coarse) {
    .link {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      min-width: var(--sw-hit-touch);
      min-height: var(--sw-hit-touch);
    }
  }

  .name {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  @media (pointer: coarse) {
    .delete,
    .name {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
