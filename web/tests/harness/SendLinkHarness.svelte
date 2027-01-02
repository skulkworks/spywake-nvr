<!--
  The sheet that sends a clip with a link, with a stand-in session, for clip-links.test.ts. Rendered once on the server.
-->
<script lang="ts">
  import { readable } from 'svelte/store';
  import type { ClipLink } from '../../src/lib/sw/api';
  import ClipLinkRows from '../../src/ui/ClipLinkRows.svelte';
  import type { ClipSource, LinkList } from '../../src/ui/clip-links';
  import SendLinkSheet from '../../src/ui/SendLinkSheet.svelte';
  import type { SessionStore } from '../../src/ui/session';
  import { provideSession } from '../../src/ui/session-context';

  let { nowUs, source, links, limits }: { nowUs: number; source?: ClipSource; links?: readonly ClipLink[]; limits: object } = $props();
  provideSession({
    client: {}, serverNowUs: () => nowUs, connection: readable({ down: false }), access: readable('current'),
    // svelte-ignore state_referenced_locally
    recorder: readable({ info: { timezone: 'UTC', capabilities: ['export.skip_gaps'], limits } }),
  } as unknown as SessionStore);
</script>

{#if source}<SendLinkSheet {source} onclose={() => {}} />{/if}
{#if links}<ClipLinkRows {links} list={{} as LinkList} who />{/if}
