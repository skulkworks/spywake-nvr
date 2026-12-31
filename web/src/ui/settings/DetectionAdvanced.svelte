<!--
  The defaults' Advanced detection, at /settings/detection/advanced, with "‹ Detection" back:
  the rows of `AdvancedRows` for the defaults every camera follows unless it has its own value. Its own page with its
  own scope and writer, so what it began ends when it goes, and Detection's work ends when this opens.
-->
<script lang="ts">
  import type { AnalysisSettings } from '../../lib/sw/api';
  import { itemIn, itemsIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import AdvancedRows from './AdvancedRows.svelte';
  import { AnalysisEditor } from './analysis-editor';
  import { defaultsChange } from './analysis-writes';
  import { useSettings } from './context';
  import { ROW_KEYS, valueWords } from './detection';
  import { analysisWriter } from './detection-item';
  import type { Item } from './engine';
  import type { RowLine } from './lines';
  import { usePage } from './scope';
  import type { Section } from './sections';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import { TRIALS_CAPABILITY } from './try-day';

  let { section }: { section: Section } = $props();

  const session = useSession();
  const settings = useSettings();
  const { entries, recorder, catalog } = session;
  const mirrored = $derived(itemIn($entries, 'analysis'));

  const page = usePage();
  const canWrite = () => settings.canWrite() && page.current().alive;

  const writer = analysisWriter(session.client, entries, recorder, page.current().context(settings.engine));
  let lines = $state.raw<ReadonlyMap<string, RowLine>>(new Map());
  let shown = $state.raw<Item<AnalysisSettings> | null>(writer.shown);
  const editor = new AnalysisEditor(writer, canWrite, (next) => {
    lines = next;
    shown = writer.shown;
  });
  /** A row's edit starts: its baseline is what the row shows now. */
  function startEdit(row: string) {
    if (writer.item) editor.start(row, { baseline: writer.begin() });
  }
  $effect(() => {
    if (mirrored) writer.observe(mirrored);
    shown = writer.shown;
  });

  const current = $derived(shown?.value ?? null);
  const noModel = $derived(!!current && (current.models ?? []).length === 0);

  /** A default is tried on a camera that follows it: one with its own value wouldn't change. */
  const tryOn = $derived($recorder?.info.capabilities.includes(TRIALS_CAPABILITY) ? (key: 'min_confidence' | 'strong_confidence') => {
    const own = itemsIn($entries, 'camera_analysis');
    return ($catalog ?? []).filter((camera) => !Object.hasOwn(own.get(camera.id)?.value ?? {}, key)).map(({ id, name }) => ({ id, name }));
  } : null);

  function setDefault(row: string, patch: Record<string, unknown>) {
    void editor.save(row, defaultsChange(patch), (value) => valueWords(ROW_KEYS[row], value.defaults));
  }
</script>

<SectionPage {section} title="Advanced detection" description="How the server looks at every camera’s picture, unless the camera has its own value."
  back={{ href: '/settings/detection', label: 'Detection' }}>
  {#if current}
    <SettingsGroup name="advanced-detection" footnote="Detection restarts on the cameras that follow these when the stream analysed or the picture proportions change.">
      <AdvancedRows values={current.defaults} {lines} dim={noModel} {tryOn} onset={setDefault} onusedefault={() => {}} onlineaction={(row) => editor.action(row)} onstart={startEdit} onend={(row) => editor.end(row)} />
    </SettingsGroup>
  {:else}
    <p class="quiet">{$entries ? 'This server has no detection settings.' : 'Loading…'}</p>
  {/if}
</SectionPage>

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }
</style>
