<!--
  Camera text: the name, the clock and anything else drawn on a camera's picture. In Viewing, the
  default text, then which text each camera shows (`CameraTextList.svelte`); on a camera's page (`cameraId`), whether it
  shows the default text or custom text, and that text. The picture, then a row for each text, edited one at a time in a sheet. Everything saves at once: a row shows
  the change while it is sent, and goes back with a line under the rows when the server refuses it.
-->
<script lang="ts">
  import './notifications.css';
  import { untrack, type Snippet } from 'svelte';
  import type { Camera, TextOverlay, TextOverlayStyle } from '../../lib/sw/api';
  import { cameraTextConfig, textZone } from '../../lib/sw/text-overlay-format';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import {
    DATE_WAYS, exampleFrame, isPattern, lookWords, MOST_TEXTS, neighbour, newText, patternAsShown, placeLabel, swapped, textAsShown, textOf, TIME_WAYS, upwards,
  } from './camera-text';
  import { cameraText, CLASH, sameText, type TextChange, TextSaves, viewingText } from './camera-text-save';
  import CameraTextList from './CameraTextList.svelte';
  import CameraTextSheet from './CameraTextSheet.svelte';
  import { seenInVideo, turnedOff } from './camera-text-off';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import type { Item } from './engine';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import TextOverlayPreview, { type TextPicture } from './TextOverlayPreview.svelte';

  let { cameraId, item, cameraAction }: { cameraId?: string; item?: Item<Camera>; cameraAction?: Snippet } = $props();
  const session = useSession();
  const { catalog, entries, recorder, viewing, connection, health } = session;

  /** What was changed here and the server's own values don't show yet (`camera-text-save.ts`). */
  let draft = $state.raw<TextChange>({});
  let message = $state('');
  const saves = untrack(() => (cameraId
    ? new TextSaves(cameraText(session.client, cameraId, () => item ?? null, () => $viewing), (next) => { draft = next; })
    : new TextSaves(viewingText(session.client, () => $viewing), (next) => { draft = next; })));

  const defaults = $derived($viewing?.value.default_text_overlays);
  const follows = $derived(cameraId !== undefined && (draft.rows === undefined ? item?.value.text_overlays_follow_defaults === true : draft.rows === 'defaults'));
  const version = $derived(cameraId ? item?.version : $viewing?.version);
  const cameras = $derived(($catalog ?? []).map((camera) => ({ camera, item: itemIn($entries, 'camera', camera.id) })));
  /** The cameras put back on the defaults here, by the version that did it. */
  let back = $state<Record<string, number>>({});
  const owners = $derived(cameras.filter(({ camera, item }) => item?.value.text_overlays_follow_defaults === false && item.version >= (back[camera.id] ?? 0)));

  // The camera in the picture: this page's, or in Viewing one that shows what is set here.
  let pick = $state('');
  const camera = $derived($catalog?.find(({ id }) => id === (cameraId ?? pick))
    ?? (cameraId ? undefined : (cameras.find((each) => !owners.includes(each)) ?? cameras[0])?.camera));
  const zone = $derived(textZone($recorder?.info.timezone));
  const zoneKnown = $derived(zone === $recorder?.info.timezone);
  const base = $derived(cameraTextConfig(camera?.name ?? item?.value.name ?? 'Camera name',
    (!cameraId || follows ? defaults : item?.value.text_overlays) ?? camera?.textOverlays, $viewing?.value, zone));
  const text = $derived.by(() => {
    const { rows, ...rest } = draft;
    return { ...base, ...rest, ...(rows && rows !== 'defaults' && { rows }) };
  });
  let picture = $state.raw<TextPicture>();
  const opened = session.serverNowUs?.() ?? Date.now() * 1000;
  const frame = $derived(exampleFrame(picture?.frame, opened));
  const off = $derived($connection.down || version === undefined || (!cameraId && defaults == null));

  type Open = { readonly kind: 'text'; readonly index: number; readonly row: TextOverlay; readonly added: boolean }
    | { readonly kind: 'look' };
  let sheet = $state.raw<Open | null>(null);
  // What the cameras write into their own video, as far as the server has seen.
  const adds = $derived(cameras.filter(({ camera }) => camera.enabled && (!cameraId || camera.id === cameraId)).map(({ camera }) => seenInVideo($health.get(camera.id), $turnedOff.get(camera.id))).filter((each) => each !== null));
  const inVideoHelp = $derived.by(() => {
    if (cameraId) return adds.length ? `This camera adds its ${adds[0]}, shown as well as the text above until you turn that off.` : 'A camera can write a clock and a name into its video itself. They show as well as the text above.';
    return adds.length ? `${adds.length} ${adds.length === 1 ? 'camera adds' : 'cameras add'} a clock or a name to the video. They show as well as the text above until you turn them off.`
      : 'A camera can write a clock and a name into its video itself. They show as well as the text above.';
  });
  let resetting = $state.raw<{ readonly id: string; readonly name: string } | null>(null);
  /** The camera's own way of writing the date or the time is being typed. */
  let typing = $state<{ date: boolean; time: boolean }>({ date: false, time: false });

  // The server's own values show the change now.
  $effect(() => {
    void version;
    untrack(() => saves.arrived());
  });

  const change = (next: TextChange) => (off ? Promise.resolve('The server isn’t answering.') : saves.change(next));
  async function changeHere(next: TextChange) {
    message = '';
    message = (await change(next))?.replace('Close this and make', 'Make') ?? '';
  }
  /** The same from a sheet, whose words are its own: refused when the text it was opened on has changed under it. */
  function changeFrom(opened: { readonly rows: readonly TextOverlay[]; readonly style: TextOverlayStyle }, next: TextChange) {
    const kept = (next.rows === undefined || sameText(opened.rows, text.rows)) && (next.style === undefined || sameText(opened.style, text.style));
    return kept ? change(next) : Promise.resolve(CLASH);
  }

  function openText(index: number) { sheet = { kind: 'text', index, row: text.rows[index], added: false }; }
  function addText() { sheet = { kind: 'text', index: text.rows.length, row: newText(text.rows), added: true }; }

  async function useDefaults() {
    const asked = resetting;
    resetting = null;
    if (!asked) return;
    if (asked.id === cameraId) return void changeHere({ rows: 'defaults' });
    message = '';
    const camera = new TextSaves(cameraText(session.client, asked.id, () => itemIn($entries, 'camera', asked.id), () => $viewing));
    if (await camera.change({ rows: 'defaults' })) message = `${asked.name} still has custom text. Try again.`;
    else back[asked.id] = camera.version;
  }
</script>

{#snippet way(kind: 'date' | 'time', title: string, ways: readonly string[])}
  {@const custom = typing[kind] || !ways.includes(text[kind])}
  <SettingsRow {title} detail={custom ? typed : undefined}>
    {#snippet control()}
      <select class="nf-select" aria-label={title} disabled={off} value={custom ? '' : text[kind]}
        onchange={(event) => {
          const { value } = event.currentTarget;
          typing[kind] = value === '';
          if (value) void changeHere({ [kind]: value });
        }}>
        {#each ways as pattern (pattern)}<option value={pattern}>{patternAsShown(kind, pattern, text, frame)}</option>{/each}
        <option value="">Another way…</option>
      </select>
    {/snippet}
  </SettingsRow>
  {#snippet typed()}
    <span class="typed">
      <input class="nf-field" aria-label="{title}, written another way" value={text[kind]} autocomplete="off" spellcheck="false" disabled={off}
        onchange={(event) => {
          const { value } = event.currentTarget;
          if (isPattern(value)) void changeHere({ [kind]: value });
          else message = `“${value}” isn’t a way to write the ${kind}. Letters for anything else go in single quotes.`;
        }} />
      <span class="help">Reads {patternAsShown(kind, text[kind], text, frame)}. {kind === 'date'
        ? 'yyyy is the year, MM or MMM the month, dd the day, EEE the weekday.' : 'HH is the hour to 24, h to 12 with a for AM or PM, mm the minute, ss the second.'}</span>
    </span>
  {/snippet}
{/snippet}

{#snippet inVideo()}
  {#if cameraAction}
    <SettingsRow id="text-in-video" title={cameraId ? 'Text the camera adds to its video' : 'Their clocks and names'} help={inVideoHelp}>
      {#snippet control()}{@render cameraAction()}{/snippet}
    </SettingsRow>
  {/if}
{/snippet}

<SettingsGroup title={cameraId ? 'Camera text' : 'Default camera text'} name="camera-text"
  footnote={cameraId ? undefined : 'Every camera shows this unless it has custom text. Each device can switch camera text off, in the Boxes menu or Settings → This device.'}>
  {#if cameraId && item}
    <SettingsRow id="camera-text" title={textOf(!follows)}
      help={follows ? 'The same as on every camera without custom text. It is set in Settings → Viewing.' : 'Only on this camera. Changes to the default text don’t reach it.'}>
      {#snippet control()}
        {#if follows}
          <button type="button" class="nf-btn" disabled={off || defaults == null} onclick={() => changeHere({ rows: [...text.rows] })}>Use Custom Text</button>
        {:else}
          <button type="button" class="nf-btn" disabled={off} onclick={() => { resetting = { id: cameraId, name: item.value.name }; }}>Use Default Text</button>
        {/if}
      {/snippet}
    </SettingsRow>
  {/if}
  {#if camera}
    {#key camera.id}
      <TextOverlayPreview id={camera.id} disabled={!camera.enabled} {text} active={sheet !== null} bind:picture />
    {/key}
  {/if}
  {#if !cameraId && camera}
    <SettingsRow title="Example" help={zoneKnown ? `Times are in the server’s time zone, ${zone}.` : 'The server’s time zone isn’t known. Times are in UTC.'}>
      {#snippet control()}
        <select class="nf-select" aria-label="Example camera" value={camera?.id} onchange={(event) => { pick = event.currentTarget.value; }}>
          {#each $catalog ?? [] as each (each.id)}<option value={each.id}>{each.name}</option>{/each}
        </select>
      {/snippet}
    </SettingsRow>
  {/if}

  {#if cameraId || defaults != null}
    {#each text.rows as row, index (index)}
      {@const says = textAsShown(row.template, text, frame)}
      {@const up = neighbour(text.rows, index, upwards(row.anchor))}
      {@const down = neighbour(text.rows, index, upwards(row.anchor) === 1 ? -1 : 1)}
      <div class="row" class:off={!row.enabled} data-text-row={index}>
        {#if !follows}
          <label class="nf-switch-hit">
            <input type="checkbox" role="switch" class="nf-switch" aria-label={`${says}, ${placeLabel(row.anchor)}`} disabled={off} checked={row.enabled}
              onchange={(event) => { const enabled = event.currentTarget.checked; void changeHere({ rows: text.rows.map((each, i) => (i === index ? { ...each, enabled } : each)) }); }} />
          </label>
        {/if}
        <span class="label">
          <span class="says">{says}</span>
          <span class="help">{placeLabel(row.anchor)}{follows && !row.enabled ? ', switched off' : ''}</span>
        </span>
        {#if !follows}
          {#if up !== null || down !== null}
            <span class="order">
              {#each [{ to: up, words: 'Move up', path: 'M5 12l5-5 5 5' }, { to: down, words: 'Move down', path: 'M5 8l5 5 5-5' }] as { to, words, path } (words)}
                <button type="button" class="nf-btn arrow" aria-label="{words}: {says}" title={words} disabled={off || to === null}
                  onclick={() => { if (to !== null) void changeHere({ rows: swapped(text.rows, index, to) }); }}>
                  <svg viewBox="0 0 20 20" aria-hidden="true"><path d={path} /></svg>
                </button>
              {/each}
            </span>
          {/if}
          <button type="button" class="nf-btn" aria-label="Edit {says}" disabled={off} onclick={() => openText(index)} data-text-edit>Edit…</button>
        {/if}
      </div>
    {:else}
      <p class="none">No text is shown.</p>
    {/each}
    {#if !follows}
      <div class="row">
        <button type="button" class="nf-btn" disabled={off || text.rows.length >= MOST_TEXTS} onclick={addText}>Add Text…</button>
        {#if text.rows.length >= MOST_TEXTS}<span class="help">Four is the most a camera can have.</span>{/if}
      </div>
    {/if}
  {/if}

  {#if !cameraId && defaults != null}
    <SettingsRow title="Font Style" help={lookWords(text.style)}>
      {#snippet control()}<button type="button" class="nf-btn" aria-label="Edit Font Style" disabled={off} onclick={() => { sheet = { kind: 'look' }; }}>Edit…</button>{/snippet}
    </SettingsRow>
    {@render way('date', 'Date', DATE_WAYS)}
    {@render way('time', 'Time', TIME_WAYS)}
  {/if}
  {#if cameraId}{@render inVideo()}{/if}
  <p class="message" role="status">{message}</p>
</SettingsGroup>

{#if !cameraId && defaults != null}
  <CameraTextList {cameras} custom={(id) => owners.some((owner) => owner.camera.id === id)} {text} {frame} {off} onreset={({ id, name }) => { resetting = { id, name }; }} />
  {#if cameraAction}<SettingsGroup title="Text the cameras add to their video" name="text-in-video">{@render inVideo()}</SettingsGroup>{/if}
{/if}

{#if sheet?.kind === 'text'}
  {@const { index, row, added } = sheet}
  <CameraTextSheet title={added ? 'Add text' : 'Edit text'} {picture} config={text} {row} {index} onsave={changeFrom}
    onremove={added ? undefined : (opened) => changeFrom(opened, { rows: opened.rows.filter((_, i) => i !== index) })} onclose={() => { sheet = null; }} />
{:else if sheet}
  <CameraTextSheet title="Font Style" {picture} config={text} onsave={changeFrom} onclose={() => { sheet = null; }} />
{/if}

{#if resetting}
  <ConfirmSheet title="Use the default text for {resetting.name}?" confirm="Use Default Text" name="text-defaults" onconfirm={useDefaults} oncancel={() => { resetting = null; }}>
    <p>Its custom text goes, and it shows the default text, set in Settings → Viewing.</p>
  </ConfirmSheet>
{/if}

<style>
  /* As a SettingsRow, with its switch first. */
  .row {
    display: flex;
    align-items: center;
    gap: var(--sw-5);
    min-height: 48px;
    padding: 10px var(--sw-6);
    border-top: 1px solid var(--sw-hairline);
  }

  :global(.row) + .none,
  .row + :global(.row) {
    border-top: 1px solid var(--sw-hairline);
  }

  .label {
    flex: 1;
    min-width: 0;
  }

  .says {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    font-variant-numeric: tabular-nums;
  }

  .off .says {
    color: var(--sw-text-3);
  }

  .help {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .order {
    display: flex;
    gap: var(--sw-2);
  }

  .arrow {
    display: grid;
    place-items: center;
    width: var(--sw-hit-pointer);
    padding: 0;
  }

  .arrow svg {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .typed {
    display: block;
    max-width: 380px;
    margin-top: var(--sw-4);
  }

  .none,
  .message {
    margin: 0;
    padding: var(--sw-5) var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .message {
    border-top: 1px solid var(--sw-hairline);
    color: var(--sw-bad-text);
  }

  .message:empty {
    display: none;
  }

  @media (max-width: 699px) {
    .row {
      gap: var(--sw-4);
      padding: 11px 14px;
    }
  }

  @media (max-width: 699px), (pointer: coarse) {
    .arrow {
      width: 36px;
    }
  }
</style>
