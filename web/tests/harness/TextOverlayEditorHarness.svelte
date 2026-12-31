<script lang="ts">
  import { untrack } from 'svelte';
  import { readable } from 'svelte/store';
  import { DEFAULT_TEXT_ROWS } from '../../src/lib/sw/text-overlay-format';
  import type { SessionStore } from '../../src/ui/session';
  import { provideSession } from '../../src/ui/session-context';
  import TextOverlayEditor from '../../src/ui/settings/TextOverlayEditor.svelte';

  let { mode }: { mode: 'viewing' | 'following' | 'own' | 'preview-own' | 'preview-following' } = $props();
  const preview = untrack(() => mode === 'preview-own' || mode === 'preview-following');
  const previewFollows = untrack(() => mode === 'preview-following');
  provideSession({
    catalog: readable(preview ? [{ id: 'gate', name: 'Gate', enabled: false }] : []),
    recorder: readable(null),
    viewing: readable({ version: 1, value: {
      default_text_overlays: [{ ...DEFAULT_TEXT_ROWS[0], anchor: 'bottom_left' }],
    } }),
    connection: readable({ down: false }),
    entries: readable(preview ? { kinds: new Map([['camera', new Map([['gate', {
      id: 'gate', version: 1, resource: { kind: 'camera', data: { text_overlays_follow_defaults: previewFollows } },
    }]])]]) } : null),
    health: readable(new Map()),
    access: readable('current'),
    grants: readable({ ready: true }),
  } as unknown as SessionStore);
  const item = untrack(() => ({
    version: 1,
    value: {
      name: 'Gate', enabled: true, endpoints: {}, settings: { main: [], sub: [] },
      text_overlays_follow_defaults: mode === 'following',
      ...(mode === 'own' ? { text_overlays: [] } : {}),
    },
  }));
</script>

<TextOverlayEditor cameraId={mode === 'viewing' || preview ? undefined : 'gate'} {item} />
