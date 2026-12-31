<!--
  A camera's page in Settings, at /settings/cameras/{id}, with "‹ Cameras" above its name.
  The header: the camera's latest still (refreshed while the page is open), its status line, its state in words with a
  link to the camera list (where its state is changed and it is removed), Rename… and Open Camera. Then the groups in
  the design's order: Recording (`CameraRecording`), Events (`CameraAnalysis`), Zones and masks, Connection,
  Camera video (`CameraVideoGroup`). A group whose
  package isn't built yet says "Coming in a later update". Everything is read from the admin mirror; writes go through
  the save engine against the camera item as the mirror has it.
-->
<script lang="ts">
  import TextOverlayEditor from './TextOverlayEditor.svelte';
  import CameraTextOff from './CameraTextOff.svelte';
  import { get } from 'svelte/store';
  import { tick, untrack } from 'svelte';
  import type { Camera, Mask, Zone } from '../../lib/sw/api';
  import { itemIn, itemsIn } from '../mirror-items';
  import { replace } from '../router';
  import { useSession } from '../session-context';
  import { stateWords } from '../settings-cameras';
  import { tileState } from '../tile-state';
  import { cameraNeighbours, cameraWebPage, headerFacts, recordingNow, STATE_SENTENCE, streamLine } from './camera-facts';
  import { captureCameraScroll } from './camera-scroll';
  import { cameraAdapter } from './camera-writes';
  import CameraRecording from './CameraRecording.svelte';
  import CameraAnalysis from './CameraAnalysis.svelte';
  import CameraStill from './CameraStill.svelte';
  import CameraVideoGroup from './CameraVideoGroup.svelte';
  import ConnectionSheet from './ConnectionSheet.svelte';
  import { useSettings } from './context';
  import { ItemWriter, type Item } from './engine';
  import RenameSheet from './RenameSheet.svelte';
  import { usePage, type Scope } from './scope';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import ZonesGroup from './ZonesGroup.svelte';

  let { section, cameraId }: { section: Section; cameraId: string } = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, catalog, health, footage, entries, removals } = session;
  const back = { href: '/settings/cameras', label: 'Cameras' };
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');

  let now = $state(Date.now());
  $effect(() => {
    const clock = setInterval(() => { now = Date.now(); }, 1_000);
    return () => clearInterval(clock);
  });

  const listed = $derived($catalog?.find((camera) => camera.id === cameraId) ?? null);
  const neighbours = $derived(cameraNeighbours($catalog ?? [], cameraId));

  function stepTo(from: HTMLElement, id: string) {
    const restore = captureCameraScroll(from);
    replace(`/settings/cameras/${id}`);
    void tick().then(restore);
  }
  const item = $derived(itemIn($entries, 'camera', cameraId));
  const logins = $derived(itemsIn($entries, 'credential'));
  const zones = $derived(areasOf(itemsIn($entries, 'zone')));
  const masks = $derived(areasOf(itemsIn($entries, 'mask')));
  /** This camera's zones or masks, by name. */
  function areasOf<T extends Zone | Mask>(items: ReadonlyMap<string, Item<T>>) {
    return [...items].filter(([, { value }]) => value.camera_id === cameraId).map(([id, areaItem]) => ({ id, ...areaItem })).sort((a, b) => a.value.name.localeCompare(b.value.name));
  }

  const cameraHealth = $derived($health.get(cameraId));
  const cameraState = $derived(listed?.state ?? 'active');
  const tone = $derived(cameraState === 'disabled' ? 'off' : tileState({ health: cameraHealth, now, timeZone }).tone);
  const recording = $derived(recordingNow($footage === null ? null : $footage.get(cameraId)));
  const facts = $derived(headerFacts(cameraHealth));
  const sentence = $derived(STATE_SENTENCE[cameraState]);

  // This page owns its sheets, progress and work that has yet to be accepted.
  const page = usePage();
  const mirrored = () => itemIn(get(entries), 'camera', cameraId);

  // A sheet's outcome is displayed only while that sheet is open.
  let sheet = $state.raw<{ readonly kind: 'rename' | 'connection'; readonly writer: ItemWriter<Camera>; readonly scope: Scope } | null>(null);
  function open(kind: 'rename' | 'connection') {
    if (!settings.canWrite()) return;
    const known = mirrored();
    if (!known) return;
    const scope = page.current().child();
    sheet = { kind, writer: new ItemWriter(cameraAdapter(session.client, cameraId, mirrored), scope.context(settings.engine), known), scope };
  }
  // The open sheet's writer hears of every mirror change.
  $effect(() => {
    const known = item;
    if (known) untrack(() => sheet?.writer.observe(known));
  });
  function closeSheet() {
    sheet?.scope.end();
    sheet = null;
  }

  /**
   * After a connection change: "Saved." and, when the camera itself was saved, that the server is connecting to it
   * again, until its health entry changes (the lines below then say whether pictures arrive). The line goes after a
   * while in any case, so it never stays when the server had nothing to reconnect.
   */
  let saved = $state.raw<{ readonly reconnecting: boolean; readonly health: unknown } | null>(null);
  let savedTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(savedTimer));
  function noteSaved(camera: boolean) {
    saved = { reconnecting: camera, health: cameraHealth };
    clearTimeout(savedTimer);
    savedTimer = setTimeout(() => { saved = null; }, camera ? 30_000 : 6_000);
  }
  $effect(() => {
    const current = cameraHealth;
    untrack(() => {
      if (saved?.reconnecting && current !== saved.health) saved = null;
    });
  });

  const login = $derived(item?.value.credential_id ? logins.get(item.value.credential_id)?.value ?? null : null);
  const management = $derived(item?.value.management ?? null);
  const managementWords = $derived(management
    ? `${management.driver === 'onvif' ? 'ONVIF' : management.driver === 'dahua' ? 'Dahua' : management.driver} · ${hostOf(management.url)}`
    : 'Not set');
  const webPage = $derived(cameraWebPage(item?.value));
  function hostOf(url: string): string {
    try {
      return new URL(url).host;
    } catch {
      return url;
    }
  }
</script>

{#snippet stepActions()}
  {#if neighbours}
    {@const prev = neighbours.prev}
    {@const next = neighbours.next}
    {@const prevLabel = `Previous camera: ${prev.name}`}
    {@const nextLabel = `Next camera: ${next.name}`}
    <span class="stepper" role="group" aria-label="Switch camera" data-camera-stepper>
      <button type="button" class="step" aria-label={prevLabel} title={prevLabel}
        onclick={(event) => stepTo(event.currentTarget, prev.id)} data-camera-step="prev">
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M12.5 4.5 7 10l5.5 5.5" /></svg>
      </button>
      <button type="button" class="step" aria-label={nextLabel} title={nextLabel}
        onclick={(event) => stepTo(event.currentTarget, next.id)} data-camera-step="next">
        <svg class="ic" viewBox="0 0 20 20" aria-hidden="true"><path d="M7.5 4.5 13 10l-5.5 5.5" /></svg>
      </button>
    </span>
  {/if}
{/snippet}

{#if !$catalog}
  <SectionPage {section} title="Camera" description={null} {back}>
    <p class="quiet">Loading…</p>
  </SectionPage>
{:else if !listed}
  <SectionPage {section} title={$removals.has(cameraId) ? $removals.get(cameraId)?.name ?? 'Camera' : 'This camera isn’t on this server'} description={null} {back}>
    <p class="quiet" data-camera-missing>
      {#if $removals.has(cameraId)}This camera is being removed. Its progress is in <a href="/settings/cameras">the camera list</a>.{:else}It may have been removed. <a href="/settings/cameras">Go to the camera list</a>.{/if}
    </p>
  </SectionPage>
{:else}
  <SectionPage {section} title={listed.name} description={null} {back} nav={neighbours ? stepActions : undefined}>
    <div data-camera-page={cameraId} data-state={cameraState}>
      <SettingsGroup name="header">
        <div class="head">
          <div class="still"><CameraStill {cameraId} disabled={cameraState === 'disabled'} every={10_000} empty={cameraState === 'disabled' ? 'No picture while the camera is disabled.' : 'No picture yet'} /></div>
          <div class="info">
            <p class="facts" data-camera-status>
              <span class="dot {tone}" aria-hidden="true"></span>
              <span data-state-words>{stateWords(cameraState, cameraHealth, now, timeZone)}</span>
              {#if facts && cameraState !== 'disabled'}<span> · {facts}</span>{/if}
              {#if recording !== null && cameraState !== 'disabled'}<span> · {recording ? 'recording' : 'not recording'}</span>{/if}
            </p>
            <p class="sentence" data-camera-sentence><b>{sentence.name}</b> {sentence.text} Change it, or remove the camera, in <a href="/settings/cameras">the camera list</a>.</p>
            <div class="actions">
              <button type="button" class="btn" disabled={!item} onclick={() => open('rename')} data-camera-rename>Rename…</button>
              <a class="btn ghost" href="/camera/{cameraId}" data-open-camera>Open Camera</a>
              {#if webPage}
                <a class="btn ghost" href={webPage} target="_blank" rel="noopener noreferrer" data-camera-web-page="header">Camera’s Web Page</a>
              {/if}
            </div>
          </div>
        </div>
      </SettingsGroup>

      <CameraRecording {cameraId} />
      <!-- The camera's Events group, wherever the server has analysis settings. -->
      <CameraAnalysis {cameraId} context={page.current().context(settings.engine)} canWrite={settings.canWrite} />
      {#if $recorder?.info.capabilities.includes('analysis.v1')}
        <ZonesGroup {cameraId} disabled={cameraState === 'disabled'} {zones} {masks} context={page.current().context(settings.engine)}
          sheetScope={() => page.current().child()} />
      {/if}

      <SettingsGroup title="Connection" name="connection"
        footnote="After a change is saved, the server connects again and the lines above show whether pictures arrive.">
        {#snippet action()}<button type="button" class="link sw-link" disabled={!item} onclick={() => open('connection')} data-connection-edit>Edit…</button>{/snippet}
        {#if saved}<p class="saved" role="status" data-connection-saved>{saved.reconnecting ? 'Saved. The server is connecting to the camera again…' : 'Saved.'}</p>{/if}
        <SettingsRow id="main-stream" stack title="Main stream" help={cameraState === 'disabled' ? 'Off while the camera is disabled' : streamLine(cameraHealth?.streams.main)}>
          {#snippet control()}<span class="address" data-stream-address="main">{item?.value.endpoints.main ?? 'None'}</span>{/snippet}
        </SettingsRow>
        <SettingsRow id="sub-stream" stack title="Sub stream" help={cameraState === 'disabled' ? 'Off while the camera is disabled' : streamLine(cameraHealth?.streams.sub)}>
          {#snippet control()}<span class="address" data-stream-address="sub">{item?.value.endpoints.sub ?? 'None'}</span>{/snippet}
        </SettingsRow>
        <SettingsRow id="login" title="Login">
          {#snippet control()}<span class="value" data-camera-login>{login ? `${login.name} (${login.username})` : 'None'}</span>{/snippet}
        </SettingsRow>
        <SettingsRow id="management" title="Camera management" help="Lets the server read and change the camera’s video settings.">
          {#snippet detail()}
            {#if webPage}
              <a class="web-link sw-link" href={webPage} target="_blank" rel="noopener noreferrer" data-camera-web-page="connection">Camera’s Web Page</a>
            {/if}
          {/snippet}
          {#snippet control()}<span class="value" data-camera-management>{managementWords}</span>{/snippet}
        </SettingsRow>
      </SettingsGroup>

      <CameraVideoGroup {cameraId} cameraName={listed.name} {item} health={cameraHealth} {cameraState} {page} />
      {#if item}
        {#key cameraId}
          <TextOverlayEditor {cameraId} {item}>
            {#snippet cameraAction()}
              {#if $recorder?.session.role === 'admin'}
                <CameraTextOff label="Turn Off…" title="Turn off the text {listed.name} adds to its video" cameras={[{ id: cameraId, name: listed.name }]} {page} />
              {/if}
            {/snippet}
          </TextOverlayEditor>
        {/key}
      {/if}
    </div>
  </SectionPage>
{/if}

{#if sheet?.kind === 'rename'}
  <RenameSheet writer={sheet.writer} scope={sheet.scope} onclose={closeSheet} />
{:else if sheet?.kind === 'connection'}
  <ConnectionSheet writer={sheet.writer} {logins} scope={sheet.scope} onclose={closeSheet} onsaved={noteSaved} />
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .quiet a,
  .sentence a {
    color: var(--sw-accent);
  }

  .head {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-6);
    padding: var(--sw-6);
  }

  .still {
    flex: 1 1 260px;
    max-width: 300px;
    border-radius: var(--sw-r-tile);
  }

  .info {
    flex: 1 1 240px;
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
    min-width: 0;
  }

  .facts,
  .sentence {
    margin: 0;
    font-size: var(--sw-size-caption);
    line-height: 1.55;
    color: var(--sw-text-2);
  }

  .sentence b {
    color: var(--sw-text);
  }

  .dot {
    display: inline-block;
    width: 7px;
    height: 7px;
    margin-right: var(--sw-2);
    border-radius: 50%;
    background: var(--sw-text-3);
    vertical-align: 1px;
  }

  .dot.live {
    background: var(--sw-live);
  }

  .dot.slow {
    background: var(--sw-slow);
  }

  .dot.bad {
    background: var(--sw-bad);
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-4);
    margin-top: auto;
  }

  .btn {
    display: inline-flex;
    align-items: center;
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    cursor: pointer;
  }

  .btn.ghost {
    border-color: transparent;
    background: none;
    color: var(--sw-text-2);
  }

  .btn.ghost:is(:hover, :focus-visible) {
    background: var(--sw-lift);
    color: var(--sw-text);
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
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
  }

  /* Under the management row's help, in the label column, so a long address beside it can never squeeze it.
     */
  .web-link {
    display: inline-block;
    margin-top: var(--sw-1);
    color: var(--sw-accent);
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    text-decoration: none;
    white-space: nowrap;
  }

  .stepper {
    display: inline-flex;
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    overflow: hidden;
  }

  .step {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: var(--sw-hit-pointer);
    min-height: var(--sw-hit-pointer);
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--sw-text);
    cursor: pointer;
    touch-action: manipulation;
  }

  .step + .step {
    border-left: 1px solid var(--sw-hairline-strong);
  }

  .step .ic {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  /* On a phone Connection's Edit…, Camera's Web Page and the camera stepper are finger-sized. */
  @media (max-width: 699px), (pointer: coarse) {
    .step {
      min-width: var(--sw-hit-touch);
      min-height: var(--sw-hit-touch);
    }

    .link {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      min-width: var(--sw-hit-touch);
      min-height: var(--sw-hit-touch);
    }

    .web-link {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
    }
  }

  .saved {
    margin: 0;
    padding: 10px var(--sw-6);
    border-bottom: 1px solid var(--sw-hairline);
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .address,
  .value {
    display: block;
    max-width: 260px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
  }

  .address {
    font-family: var(--sw-mono);
  }

  @media (max-width: 699px) {
    .still {
      max-width: none;
    }

    .address,
    .value {
      max-width: 100%;
    }
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
