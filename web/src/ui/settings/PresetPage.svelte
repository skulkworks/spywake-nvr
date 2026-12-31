<!--
  A preset's page, at /settings/recording/presets/{id}: the same rows as a camera's Recording
  group, each "Set in this preset" with Use default, or "Default" where the defaults give it; the cameras that follow
  it; Rename… and Delete Preset…, which is refused while cameras follow it, naming them.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import type { Template } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import { namesText } from '../words';
  import { navigate } from '../router';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import { useSettings } from './context';
  import { ItemWriter, type Baseline } from './engine';
  import { outcomeLine, type RowLine as Line } from './lines';
  import { recordingMirror } from './recording-data';
  import { policyWriter, recordingContext } from './recording-page';
  import { policyAdapter, presetUsers } from './recording-writes';
  import RecordingRows from './RecordingRows.svelte';
  import RenameSheet from './RenameSheet.svelte';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';

  let { section, presetId }: { section: Section; presetId: string } = $props();

  const session = useSession();
  const { recorder } = session;
  const settings = useSettings();
  const { connection } = settings;
  // svelte-ignore state_referenced_locally
  const id = presetId;
  const context = recordingContext();
  const { mirror, connected, status } = context;
  const writer = policyWriter(context, { kind: 'preset', id });
  const scope = context.scope();
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const timedStills = $derived($recorder?.info.capabilities.includes('stills.timed') ?? false);
  const back = { href: '/settings/recording', label: 'Recording' };

  const preset = $derived($mirror.presets.get(id) ?? null);
  const users = $derived(presetUsers(id, $mirror.cameras));
  let line = $state.raw<Line | null>(null);
  let deleted = $state(false);

  // Each sheet owns its writer and scope (as the camera page's do), so a cancelled sheet's late answer touches nothing.
  const mirrored = () => recordingMirror(get(session.entries)).presets.get(id) ?? null;
  let sheet = $state.raw<{ readonly kind: 'rename' | 'delete'; readonly writer: ItemWriter<Template>; readonly scope: Scope; readonly baseline: Baseline<Template> | null } | null>(null);
  function open(kind: 'rename' | 'delete') {
    if (!settings.canWrite() || !preset) return;
    line = null;
    if (kind === 'delete' && users.length) {
      line = { tone: 'bad', text: refusedWords(users.map((user) => user.name)) };
      return;
    }
    const own = scope.child();
    const sheetWriter = new ItemWriter(policyAdapter<Template>(session.client, { kind: 'preset', id }, mirrored),
      own.context(settings.engine), preset);
    sheet = { kind, writer: sheetWriter, scope: own, baseline: kind === 'delete' ? sheetWriter.begin() : null };
  }
  function closeSheet() {
    sheet?.scope.end();
    sheet = null;
  }
  const refusedWords = (names: readonly string[]) =>
    `“${preset?.value.name ?? 'This preset'}” can’t be deleted while ${namesText(names)} ${names.length === 1 ? 'follows' : 'follow'} it. Change ${names.length === 1 ? 'its' : 'their'} Settings from first.`;

  let deleting = $state(false);
  async function remove() {
    const open = sheet;
    if (open?.kind !== 'delete' || !open.baseline || deleting || !settings.canWrite()) return;
    deleting = true;
    const outcome = await open.writer.remove(open.baseline);
    deleting = false;
    if (!open.scope.alive) return;
    closeSheet();
    if (outcome.kind === 'deleted' || outcome.kind === 'gone') {
      deleted = true;
      navigate('/settings/recording');
      return;
    }
    if (outcome.kind === 'refused' && outcome.code === 'in_use') {
      line = { tone: 'bad', text: refusedWords(presetUsers(id, $mirror.cameras).map((user) => user.name)) };
      return;
    }
    line = outcomeLine(outcome, { say: (value) => `“${value.name}”`, shown: preset?.value ?? { name: '', settings: { main: [], sub: [] } } });
  }
</script>

{#if !preset}
  <SectionPage {section} title={deleted ? 'Preset deleted' : 'This preset isn’t on this server'} description={null} {back}>
    <p class="quiet" data-preset-missing>It may have been deleted. <a href="/settings/recording">Go to Recording</a>.</p>
  </SectionPage>
{:else}
  <SectionPage {section} title={preset.value.name} description="A preset changes only the values it sets. The rest come from the defaults, and anything set on a camera wins over both." {back}>
    {#snippet actions()}
      <button type="button" class="btn" disabled={$connection.down} onclick={() => open('rename')} data-preset-rename>Rename…</button>
      <button type="button" class="btn" disabled={$connection.down} onclick={() => open('delete')} data-preset-delete>Delete Preset…</button>
    {/snippet}
    <div data-preset-page={id}>
      {#if line}<div class="line"><RowLine {line} /></div>{/if}
      <SettingsGroup title="Recording" name="preset-recording">
        <RecordingRows target={{ kind: 'preset', id }} {writer} {scope} mirror={$mirror} connected={$connected}
          streamsHref={`/settings/recording/presets/${id}/streams`} {timeZone} {timedStills} timedStillsAll={$status?.timed_stills} />
      </SettingsGroup>
      <SettingsGroup title="Cameras that follow it" name="preset-cameras" footnote="A camera follows a preset when its Settings from names it.">
        {#each users as user (user.id)}
          <a class="camera" href={`/settings/cameras/${user.id}`} data-preset-user={user.id}>{user.name}</a>
        {:else}
          <p class="quiet inset">No camera follows this preset yet. Choose it in a camera’s Settings from.</p>
        {/each}
      </SettingsGroup>
    </div>
  </SectionPage>
{/if}

{#if sheet?.kind === 'rename'}
  <RenameSheet writer={sheet.writer} scope={sheet.scope} onclose={closeSheet} title="Rename Preset" help="Shown wherever cameras choose a preset." />
{:else if sheet?.kind === 'delete'}
  <ConfirmSheet title={`Delete “${preset?.value.name ?? 'this preset'}”?`} confirm="Delete Preset" danger busy={deleting} onconfirm={() => void remove()} oncancel={closeSheet} name="delete-preset">
    <p>No camera follows it, so nothing any camera records changes.</p>
  </ConfirmSheet>
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .quiet.inset {
    margin: 0;
    padding: 14px var(--sw-6);
  }

  .quiet a {
    color: var(--sw-accent);
  }

  .line {
    margin-top: var(--sw-5);
  }

  .camera {
    display: block;
    padding: 12px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text);
    text-decoration: none;
  }

  .camera + .camera {
    border-top: 1px solid var(--sw-hairline);
  }

  .camera:is(:hover, :focus-visible) {
    background: var(--sw-lift);
  }

  .btn {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (pointer: coarse) {
    .btn,
    .camera {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
