<!-- The confirm sheet with a stand-in session (its event socket and access only), for settings-confirm-sheet.test.ts. -->
<script lang="ts">
  import { untrack } from 'svelte';
  import { readable } from 'svelte/store';
  import type { Access, SessionStore } from '../../src/ui/session';
  import { provideSession } from '../../src/ui/session-context';
  import ConfirmSheet from '../../src/ui/settings/ConfirmSheet.svelte';

  let { down, access, busy = false }: { down: boolean; access: Access; busy?: boolean } = $props();
  // Rendered once on the server: the stores are read once, so they are made from the props as they are then.
  const stores = untrack(() => ({ connection: readable({ down, retryAt: null }), access: readable(access) }));
  provideSession(stores as unknown as SessionStore);
</script>

<ConfirmSheet title="Delete older footage?" confirm="Delete Older Footage" danger {busy} onconfirm={() => {}} oncancel={() => {}}>
  <p>What happens.</p>
</ConfirmSheet>
