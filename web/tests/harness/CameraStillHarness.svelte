<!--
  A camera thumbnail with a stand-in session (its server, event socket, access, grants and health), for
  camera-still.test.ts. Rendered once on the server: the stores are made from the props as they are then.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { readable } from 'svelte/store';
  import type { Health } from '../../src/lib/sw/api';
  import type { Access, GrantsState, SessionStore } from '../../src/ui/session';
  import { provideSession } from '../../src/ui/session-context';
  import CameraStill from '../../src/ui/settings/CameraStill.svelte';

  let { cameraId, access, grants, health }: { cameraId: string; access: Access; grants: GrantsState; health: Health } = $props();
  const stores = untrack(() => ({
    recorder: readable({ info: { capabilities: ['cameras.frame'] }, session: { role: 'admin' } }),
    connection: readable({ down: false, retryAt: null }),
    access: readable(access),
    grants: readable(grants),
    health: readable(new Map([[cameraId, health]])),
    entries: readable(null),
  }));
  provideSession(stores as unknown as SessionStore);
</script>

<CameraStill {cameraId} />
