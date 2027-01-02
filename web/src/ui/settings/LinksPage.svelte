<!--
  Settings → Shared links: every clip that was sent from this server with a link and still works, whoever sent it, with
  Copy Link and End Link…. Who may send them is on each person's page in People.
-->
<script lang="ts">
  import ClipLinkRows from '../ClipLinkRows.svelte';
  import { LinkList } from '../clip-links';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import SectionPage from './SectionPage.svelte';
  import type { Section } from './sections';
  import SettingsGroup from './SettingsGroup.svelte';

  let { section }: { section: Section } = $props();

  const session = useSession();
  const { connection } = session;
  const list = new LinkList(session.client, () => void session.checkAccess());
  const { links } = list;
  $effect(() => { if (!$connection.down && pageVisible()) return list.look(); });
</script>

<SectionPage {section}>
  <div data-settings-row="shared-links">
    {#if !$links}
      <p class="quiet" role="status">Loading…</p>
    {:else}
      <SettingsGroup name="shared-links" footnote={who}>
        {#if $links.length}<ClipLinkRows links={$links} {list} who />
        {:else}<p class="none" data-no-links>No links are out.</p>{/if}
      </SettingsGroup>
    {/if}
  </div>
</SectionPage>

{#snippet who()}Administrators can send links. For anybody else, switch it on on their page in <a class="sw-link" href="/settings/people">People</a>.{/snippet}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .none {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }
</style>
