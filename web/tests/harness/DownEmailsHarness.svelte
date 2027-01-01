<!--
  The email when this server is down with a stand-in session and Settings screen, for settings-down-watch.test.ts. Rendered
  once on the server, from the stores as they are then.
-->
<script lang="ts">
  import { readable } from 'svelte/store';
  import type { SessionStore } from '../../src/ui/session';
  import { provideSession } from '../../src/ui/session-context';
  import { provideSettings } from '../../src/ui/settings/context';
  import DownEmails from '../../src/ui/settings/DownEmails.svelte';

  provideSession({ recorder: readable(null), entries: readable(null) } as unknown as SessionStore);
  provideSettings({ canWrite: () => true } as unknown as Parameters<typeof provideSettings>[0]);
</script>

<DownEmails writable={true} online={true} />
