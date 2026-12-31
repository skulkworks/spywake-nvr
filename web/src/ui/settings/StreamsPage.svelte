<!--
  Main and sub stream separately: each stream's mode, before and after, keep, use at most and
  save to, for the defaults (/settings/recording/streams), a preset (/settings/recording/presets/{id}/streams) or a
  camera (/settings/cameras/{id}/streams), each with its source as on the simple rows.
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import type { Target } from './recording';
  import { policyWriter, recordingContext } from './recording-page';
  import RecordingRows from './RecordingRows.svelte';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';

  let { section, target, back, description }: {
    section: Section;
    target: Target;
    back: { readonly href: string; readonly label: string };
    description: string;
  } = $props();

  const { recorder } = useSession();
  // svelte-ignore state_referenced_locally
  const fixed = target;
  const context = recordingContext();
  const { mirror, connected, status } = context;
  const timedStillsAll = $derived($status?.timed_stills);
  const timedStillsStatus = $derived(fixed.kind === 'camera' ? timedStillsAll?.find((each) => each.camera_id === fixed.id) : undefined);
  const writer = policyWriter(context, fixed);
  const scope = context.scope();
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const timedStills = $derived($recorder?.info.capabilities.includes('stills.timed') ?? false);
</script>

<SectionPage {section} title="Main and sub stream separately" {description} {back}>
  <div data-streams-page={fixed.kind}>
    <SettingsGroup title="Main stream" name="main-stream">
      <RecordingRows target={fixed} {writer} {scope} stream="main" mirror={$mirror} connected={$connected} {timeZone} {timedStills} {timedStillsStatus} {timedStillsAll} />
    </SettingsGroup>
    <SettingsGroup title="Sub stream" name="sub-stream"
      footnote="Events take their before and after from the main stream. Changing Save to restarts that stream’s recording, which leaves a short gap in its footage.">
      <RecordingRows target={fixed} {writer} {scope} stream="sub" mirror={$mirror} connected={$connected} {timeZone} {timedStills} />
    </SettingsGroup>
  </div>
</SectionPage>
