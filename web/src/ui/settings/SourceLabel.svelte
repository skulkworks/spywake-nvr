<!--
  Where a row's value comes from, beside its control on a camera's page: a quiet "Default",
  or an orange dot with "Own value" and a Use default link, which removes the camera's own value so it follows the
  defaults again.
-->
<script lang="ts">
  import type { Source } from './detection';

  let { source, onusedefault, disabled = false }: { source: Source; onusedefault: () => void; disabled?: boolean } = $props();
</script>

{#if source.kind === 'default'}
  <span class="default" data-source="default">Default</span>
{:else}
  <span class="own" data-source="own"><span class="dot" aria-hidden="true"></span>Own value</span>
  <button type="button" class="use sw-link" {disabled} onclick={onusedefault} data-use-default>Use default</button>
{/if}

<style>
  .default {
    color: var(--sw-text-3);
  }

  .own {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--sw-accent);
  }

  .dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--sw-accent);
  }

  .use {
    margin-left: var(--sw-3);
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent);
    font: inherit;
    cursor: pointer;
  }

  .use:disabled {
    opacity: 0.5;
    cursor: default;
  }

  @media (pointer: coarse) {
    .use {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
    }
  }
</style>
