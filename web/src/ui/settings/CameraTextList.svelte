<!--
  In Viewing, which text each camera shows: Default text, set above it, or Custom text and what that says, with the way
  back. A camera the server has seen write a clock or a name into its own video says that too.
-->
<script lang="ts">
  import type { Camera } from '../../lib/sw/api';
  import type { TextConfig, TextFrame } from '../../lib/sw/text-overlay-format';
  import type { CatalogCamera } from '../cameras';
  import { useSession } from '../session-context';
  import { textAsShown, textOf } from './camera-text';
  import { seenInVideo, turnedOff } from './camera-text-off';
  import type { Item } from './engine';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';

  let { cameras, custom, text, frame, off, onreset }: {
    cameras: readonly { readonly camera: CatalogCamera; readonly item: Item<Camera> | null | undefined }[];
    /** Whether the camera has text of its own now. */
    custom: (id: string) => boolean;
    text: TextConfig;
    frame: TextFrame;
    off: boolean;
    onreset: (camera: { readonly id: string; readonly name: string }) => void;
  } = $props();
  const { health } = useSession();
  // The disabled ones last: they show nothing now.
  const listed = $derived([...cameras].sort((a, b) => Number(b.camera.enabled) - Number(a.camera.enabled)));
</script>

<SettingsGroup title="Text on each camera" name="cameras-text" footnote="To give a camera custom text, open it.">
  {#each listed as { camera, item } (camera.id)}
    {@const own = custom(camera.id)}
    {@const adds = seenInVideo($health.get(camera.id), $turnedOff.get(camera.id))}
    <SettingsRow title={camera.name}>
      {#snippet detail()}
        <span class="uses" class:own data-text-use={own ? 'custom' : 'default'}>
          {#if !item}Loading…{:else}<b>{textOf(own)}</b>{#if own}: {item.value.text_overlays?.filter(({ enabled }) => enabled)
            .map(({ template }) => textAsShown(template, { ...text, name: camera.name }, frame)).join(' · ') || 'none shown'}{/if}{/if}{camera.enabled ? '' : ' · Camera disabled'}
        </span>
        {#if adds && camera.enabled}<span class="uses">The camera adds its {adds} to its video as well.</span>{/if}
      {/snippet}
      {#snippet control()}
        {#if own}<button type="button" class="nf-btn" aria-label="Use Default Text for {camera.name}" disabled={off} onclick={() => onreset(camera)}>Use Default Text</button>{/if}
        <a class="open sw-link" href="/settings/cameras/{camera.id}?row=camera-text" aria-label="Open {camera.name}">Open</a>
      {/snippet}
    </SettingsRow>
  {:else}
    <p class="none">There are no cameras yet.</p>
  {/each}
</SettingsGroup>

<style>
  .uses {
    display: block;
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  b {
    font-weight: inherit;
  }

  .own b {
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text);
  }

  .open {
    color: var(--sw-accent);
    font-size: var(--sw-size-small);
    text-decoration: none;
  }

  .none {
    margin: 0;
    padding: var(--sw-5) var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  @media (max-width: 699px), (pointer: coarse) {
    .open {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
    }
  }
</style>
