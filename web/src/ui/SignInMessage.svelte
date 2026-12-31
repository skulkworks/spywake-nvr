<!-- One sentence on the sign-in card with its icon: something that failed, a wait, or something to know. -->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import './sign-in.css';

  let { kind = 'bad', children }: { kind?: 'bad' | 'wait' | 'info'; children: Snippet } = $props();
</script>

<p class={['si-message', kind]}>
  <svg viewBox="0 0 20 20" aria-hidden="true">
    {#if kind === 'bad'}<path d="M10 3.5 17.5 16.5h-15z" /><path d="M10 8.5v3.5M10 14.3v.2" />
    {:else if kind === 'wait'}<circle cx="10" cy="10" r="7" /><path d="M10 6v4l2.7 1.6" />
    {:else}<circle cx="10" cy="10" r="7" /><path d="M10 9.5v4M10 6.5v.2" />{/if}
  </svg><span>{@render children()}</span>
</p>
