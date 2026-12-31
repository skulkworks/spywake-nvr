<!--
  Settings → Recording: the defaults every camera follows, the presets, and the cameras with
  their own recording settings, at /settings/recording; the per-stream page of the defaults at
  /settings/recording/streams; a preset's page at /settings/recording/presets/{id} and its per-stream page under it.
-->
<script lang="ts">
  import { useSettings } from './context';
  import type { SectionPageProps } from './pages';
  import PresetPage from './PresetPage.svelte';
  import RecordingOverview from './RecordingOverview.svelte';
  import SettingsPage from './SettingsPage.svelte';
  import StreamsPage from './StreamsPage.svelte';

  let { section, rest }: SectionPageProps = $props();
  const { phone } = useSettings();
</script>

{#if rest.length === 0}
  <RecordingOverview {section} />
{:else if rest.length === 1 && rest[0] === 'streams'}
  <StreamsPage {section} target={{ kind: 'defaults' }} back={{ href: '/settings/recording', label: 'Recording' }}
    description="The defaults for each stream. A camera that follows them records this way unless it has its own." />
{:else if rest.length === 2 && rest[0] === 'presets'}
  {#key rest[1]}<PresetPage {section} presetId={rest[1]} />{/key}
{:else if rest.length === 3 && rest[0] === 'presets' && rest[2] === 'streams'}
  {#key rest[1]}
    <StreamsPage {section} target={{ kind: 'preset', id: rest[1] }} back={{ href: `/settings/recording/presets/${rest[1]}`, label: 'Preset' }}
      description="What this preset sets for each stream. Values marked Default come from the defaults." />
  {/key}
{:else}
  <SettingsPage section="unknown" title="Nothing in Settings at this address" back={$phone ? { href: '/settings/recording', label: 'Recording' } : null} offline={null} onretry={() => {}}>
    <p class="lost"><a href="/settings/recording">Go to Recording</a></p>
  </SettingsPage>
{/if}

<style>
  .lost {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
  }

  .lost a {
    color: var(--sw-accent);
  }
</style>
