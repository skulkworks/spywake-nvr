<script lang="ts">
  // The sheet shown over the dimmed screen when the session ends while someone is using the application.
  // Everything behind it is inert (SessionRoot sets that); Tab and Shift-Tab also wrap inside the sheet.
  import BrandMark from './BrandMark.svelte';
  import SignInForm from './SignInForm.svelte';
  import SignInMessage from './SignInMessage.svelte';
  import { holdTab } from './modal-focus';
  import { currentRoute, formatRoute } from './router';
  import { DEMO } from './demo';
  import { useSession } from './session-context';
  import { signInAddress } from './sign-in';
  import StartVisit from './StartVisit.svelte';
  import './sign-in.css';

  const id = $props.id();
  let sheet: HTMLElement;
  const session = useSession();
  /** A visit to a demo that has run out, and not a sign-in. */
  const visit = $derived($session.phase === 'ended' && $session.info.demo === true);
  let leaving = $state(false);
  let leaveFailed = $state(false);
  async function leave() {
    leaving = true;
    leaveFailed = !(await session.signOut());
    leaving = false;
  }
</script>

<svelte:document onkeydown={(event) => { holdTab(sheet, event); }} />

<div class="scrim">
  <div
    bind:this={sheet}
    class="si-card sheet"
    role="dialog"
    aria-modal="true"
    aria-labelledby="{id}-title"
    aria-describedby="{id}-text"
  >
    <div class="si-head">
      <BrandMark size={64} />
      <h2 class="si-title" id="{id}-title">{visit ? DEMO.endedTitle : 'You’ve been signed out'}</h2>
    </div>
    {#if visit}
      <p class="si-text" id="{id}-text">{DEMO.endedText}</p>
      {#if leaveFailed}<div role="alert"><SignInMessage>{DEMO.away}</SignInMessage></div>{/if}
      <StartVisit label={DEMO.again}>
        {#snippet link()}<button class="si-link" type="button" disabled={leaving} onclick={leave}>{DEMO.leave}</button>{/snippet}
      </StartVisit>
    {:else}
      <p class="si-text" id="{id}-text">This browser was removed from the server, or the session ran out. Sign in again to come back here.</p>
      <SignInForm>
        {#snippet link()}<a class="si-link" href={signInAddress(formatRoute(currentRoute()))}>Use email and password</a>{/snippet}
      </SignInForm>
    {/if}
  </div>
</div>

<style>
  /* The scrim scrolls when the sheet is taller than the window; the sheet's auto margins centre it otherwise. */
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 100;
    display: flex;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: max(var(--sw-6), env(safe-area-inset-top)) max(var(--sw-6), env(safe-area-inset-right))
      max(var(--sw-6), env(safe-area-inset-bottom)) max(var(--sw-6), env(safe-area-inset-left));
    background: rgba(0, 0, 0, 0.62);
  }

  .sheet {
    margin: auto;
    box-shadow: var(--sw-shadow-panel);
  }
</style>
