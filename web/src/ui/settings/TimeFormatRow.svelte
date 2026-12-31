<!--
  Settings → Server → About → Time format (CLOCK): 24-hour or 12-hour, for every time of day on every
  device signed in to this server and in the server's emails. It is a field of the server's Viewing item, which every
  device follows through the mirror, so it is one of Viewing's rows (`viewing-rows.ts`), only on this page.
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import Segmented from './Segmented.svelte';
  import { TIME_FORMAT_HELP } from './server';
  import SettingsRow from './SettingsRow.svelte';
  import { useViewingRows } from './viewing-rows';
  import { fieldValue, TIME_FORMAT } from './viewing-writes';

  const { connection, access } = useSession();
  const rows = useViewingRows({ href: '/settings/server', setting: 'Time format' });
  const { view } = rows;

  const value = $derived($view.shown ? fieldValue('time_format', $view.shown.value) : null);
  const writable = $derived(!$connection.down && $access === 'current' && !$view.unread.time_format);
</script>

{#if value !== null}
  <SettingsRow id="time-format" title="Time format" help={TIME_FORMAT_HELP} line={$view.lines.time_format?.line ?? null}
    onlineaction={(kind) => rows.act('time_format', kind)}>
    {#snippet control()}
      <span id="time-format-title" hidden>Time format</span>
      <fieldset disabled={!writable}>
        <Segmented name="time-format" labelledby="time-format-title" data-time-format={value} options={TIME_FORMAT} {value}
          onchange={(next) => rows.change('time_format', next)} />
      </fieldset>
    {/snippet}
  </SettingsRow>
{/if}

<style>
  fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }

  fieldset:disabled {
    opacity: 0.5;
  }
</style>
