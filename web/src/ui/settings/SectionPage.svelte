<!--
  A section's page as every section draws it: `SettingsPage` with the section's title and description, the banner on
  server pages while the server isn't answering, and on a phone "‹ Settings" back to the list. A sub-page (a camera's
  page) passes its own title and way back.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { useSettings } from './context';
  import type { Section } from './sections';
  import SettingsPage from './SettingsPage.svelte';

  let { section, title, description, back, nav, actions, children }: {
    section: Section;
    title?: string;
    description?: string | null;
    back?: { readonly href: string; readonly label: string } | null;
    nav?: Snippet;
    actions?: Snippet;
    children: Snippet;
  } = $props();

  const settings = useSettings();
  const { connection, phone } = settings;
  const offline = $derived(section.part === 'server' && $connection.down ? { retryAt: $connection.retryAt } : null);
  const way = $derived(back ?? ($phone ? { href: '/settings', label: 'Settings' } : null));
</script>

<SettingsPage
  section={section.id}
  title={title ?? section.label}
  description={description === null ? undefined : description ?? section.description}
  back={way}
  {nav}
  {actions}
  {offline}
  onretry={settings.retry}
>
  {@render children()}
</SettingsPage>
