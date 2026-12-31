<!--
  Settings → People: the list (`PeopleList`) at /settings/people, and a person's page
  (`PersonPage`) at /settings/people/<ID>. Each is its own component, so leaving one takes its sheets and requests with
  it.
-->
<script lang="ts">
  import type { SectionPageProps } from './pages';
  import PeopleList from './PeopleList.svelte';
  import PersonPage from './PersonPage.svelte';
  import SectionPage from './SectionPage.svelte';
  import './people.css';

  let { section, rest }: SectionPageProps = $props();
</script>

{#if rest.length === 1}
  {#key rest[0]}
    <PersonPage {section} id={rest[0]} />
  {/key}
{:else if rest.length > 1}
  <SectionPage {section} title="Nothing in Settings at this address" description={null} back={{ href: '/settings/people', label: 'People' }}>
    <p class="quiet"><a href="/settings/people">Go to People</a></p>
  </SectionPage>
{:else}
  <PeopleList {section} />
{/if}

<style>
  .quiet {
    margin: var(--sw-6) 0 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .quiet a {
    color: var(--sw-accent);
  }
</style>
