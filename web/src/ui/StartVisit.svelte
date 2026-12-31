<!-- The button that begins a visit to a demo server, with why it didn't: on the sign-in page and on the sheet of a visit that has ended. -->
<script lang="ts">
  import { onMount, type Snippet } from 'svelte';
  import { DEMO } from './demo';
  import { useSession } from './session-context';
  import SignInMessage from './SignInMessage.svelte';
  import './sign-in.css';

  let { label, link }: { label: string; /** What else can be done, under the button. */ link: Snippet } = $props();
  const session = useSession();
  const visit = session.visit;
  let button: HTMLButtonElement;
  onMount(() => button.focus());
</script>

<div class="si-form">
  <div role="alert">{#if $visit.problem}<SignInMessage kind="wait">{$visit.problem}</SignInMessage>{/if}</div>
  <div class="si-actions">
    <button bind:this={button} class="si-main" type="button" disabled={$visit.busy} aria-busy={$visit.busy} data-start-visit onclick={() => session.startVisit()}>{$visit.problem ? DEMO.retry : label}</button>
    <div class="si-links">{@render link()}</div>
  </div>
</div>

<style>
  [role='alert']:empty {
    display: none;
  }
</style>
