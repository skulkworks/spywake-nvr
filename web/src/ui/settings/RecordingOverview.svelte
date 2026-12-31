<!--
  The Recording page: Defaults (the camera rows without sources, then, from the server’s storage figures, what that
  means on the drive), Presets (what each sets and how many cameras follow it; New Preset…), and Cameras with their own
  recording settings (what each sets, with Use Defaults).
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import { namesText } from '../words';
  import { navigate } from '../router';
  import { useSettings } from './context';
  import NewPresetSheet from './NewPresetSheet.svelte';
  import { hasOwnRecording, ownSummary, presetSummary, sizeWords } from './recording';
  import { policyWriter, recordingContext } from './recording-page';
  import { presetUsers } from './recording-writes';
  import RecordingRows from './RecordingRows.svelte';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import UseDefaultsSheet from './UseDefaultsSheet.svelte';
  import type { RowLine } from './lines';

  let { section }: { section: Section } = $props();

  const { recorder, catalog } = useSession();
  const settings = useSettings();
  const { connection } = settings;
  const context = recordingContext();
  const { mirror, connected, status } = context;
  const writer = policyWriter(context, { kind: 'defaults' });
  const scope = context.scope();
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const timedStills = $derived($recorder?.info.capabilities.includes('stills.timed') ?? false);
  const locationName = (id: unknown) => typeof id === 'string' ? $mirror.locations.get(id)?.name ?? 'A removed location' : 'Nowhere';

  /** The drive line: what the defaults mean on the drive the main stream records to. */
  const driveLine = $derived.by(() => {
    if (!$status) return '';
    const location = $mirror.defaults?.value.main.find((leaf) => leaf.key === 'location_id')?.value;
    const space = typeof location === 'string' ? $status.storage.find((each) => each.id === location) : undefined;
    if (!space || space.estimated_days == null) return '';
    const days = Math.round(space.estimated_days);
    const took = space.written_24h_bytes == null ? '' : `: the last 24 hours took ${sizeWords(space.written_24h_bytes)}`;
    return ` At these settings ${locationName(location)} holds about ${days === 1 ? '1 day' : `${days} days`}${took}.`;
  });

  const presets = $derived([...$mirror.presets].sort((a, b) => a[1].value.name.localeCompare(b[1].value.name)));
  const own = $derived(($catalog ?? []).filter((camera) => {
    const item = $mirror.cameras.get(camera.id);
    return item ? hasOwnRecording(item.value) : false;
  }));

  let sheet = $state.raw<{ readonly kind: 'new-preset' } | { readonly kind: 'use-defaults'; readonly cameraId: string } | null>(null);
  /** What a Use Defaults write still out when its sheet closed ended with, on the camera's row. */
  let reports = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  function report(cameraId: string, line: RowLine | null) {
    const next = new Map(reports);
    if (line) next.set(cameraId, line);
    else next.delete(cameraId);
    reports = next;
  }
  /** Reports for cameras no longer listed (their own values are gone), said under the group with the camera's name. */
  const unlisted = $derived([...reports].filter(([id]) => !own.some((camera) => camera.id === id)));
</script>

<SectionPage {section}>
  <SettingsGroup title="Defaults" name="defaults"
    footnote={`Changing Save to restarts each affected stream’s recording, which leaves a short gap in its footage.${driveLine}`}>
    <RecordingRows target={{ kind: 'defaults' }} {writer} {scope} mirror={$mirror} connected={$connected} streamsHref="/settings/recording/streams"
      {timeZone} {timedStills} timedStillsAll={$status?.timed_stills} />
  </SettingsGroup>

  <SettingsGroup title="Presets" name="presets" footnote="A camera follows the defaults or one preset. Anything set on the camera itself wins over both.">
    {#snippet action()}
      <button type="button" class="link sw-link" disabled={$connection.down} onclick={() => { sheet = { kind: 'new-preset' }; }} data-settings-row="presets" data-new-preset>New Preset…</button>
    {/snippet}
    {#each presets as [id, preset] (id)}
      {@const users = presetUsers(id, $mirror.cameras)}
      <SettingsRow id={`preset-${id}`} title={preset.value.name} href={`/settings/recording/presets/${id}`}
        help={`${presetSummary(preset.value, locationName)}${users.length ? ` · ${namesText(users.map((user) => user.name))}` : ''}`}>
        {#snippet control()}<span class="count" data-preset-count={id}>{users.length === 0 ? 'No cameras' : users.length === 1 ? '1 camera' : `${users.length} cameras`}</span>{/snippet}
      </SettingsRow>
    {:else}
      <p class="empty">No presets yet. A preset sets several values at once for the cameras that follow it.</p>
    {/each}
  </SettingsGroup>

  <SettingsGroup title="Cameras with their own recording settings" name="own"
    footnote="Use Defaults removes only a camera’s own recording and retention values; its camera video and detection settings stay.">
    {#each unlisted as [id, line] (id)}
      <p class="empty" data-own-report={id}>{$mirror.cameras.get(id)?.value.name ?? 'A removed camera'}: {line.text}</p>
    {/each}
    {#each own as camera (camera.id)}
      {@const item = $mirror.cameras.get(camera.id)}
      <SettingsRow id={`own-${camera.id}`} title={camera.name} help={item ? ownSummary(item.value, locationName) : ''} line={reports.get(camera.id)}>
        {#snippet control()}
          <a class="ghost sw-link" href={`/settings/cameras/${camera.id}`}>Open</a>
          <button type="button" class="btn" disabled={$connection.down} onclick={() => { report(camera.id, null); sheet = { kind: 'use-defaults', cameraId: camera.id }; }}
            data-use-defaults={camera.id}>Use Defaults</button>
        {/snippet}
      </SettingsRow>
    {:else}
      <p class="empty" data-own-empty>Every camera follows the defaults or a preset.</p>
    {/each}
  </SettingsGroup>
</SectionPage>

{#if sheet?.kind === 'new-preset'}
  <NewPresetSheet parent={scope} onclose={() => { sheet = null; }} oncreated={(id) => { sheet = null; navigate(`/settings/recording/presets/${id}`); }} />
{:else if sheet?.kind === 'use-defaults'}
  <UseDefaultsSheet cameraId={sheet.cameraId} mirror={$mirror} parent={scope} {timeZone} onclose={() => { sheet = null; }} onreport={report} />
{/if}

<style>
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  .link:disabled,
  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .count {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .empty {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .btn {
    min-height: 30px;
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-caption);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    white-space: nowrap;
  }

  .ghost {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-2);
    text-decoration: none;
  }

  @media (pointer: coarse) {
    .btn,
    .link,
    .ghost {
      min-height: var(--sw-hit-touch);
      display: inline-flex;
      align-items: center;
    }
  }
</style>
