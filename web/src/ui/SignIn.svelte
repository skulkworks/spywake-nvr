<script lang="ts">
  // The sign-in card, drawn inside the frame's sign-in route with only the brand in the bar.
  import SignInForm from './SignInForm.svelte';
  import SignInMessage from './SignInMessage.svelte';
  import AccountSignIn from './AccountSignIn.svelte';
  import BrandMark from './BrandMark.svelte';
  import { useSession } from './session-context';
  import { DEMO } from './demo';
  import StartVisit from './StartVisit.svelte';
  import { PROBLEM_TEXT } from './sign-in';
  import { TICKET_TEXT, type AccountStep, type TicketProblem } from './account-sign-in';
  import './sign-in.css';

  let { passwordMode, linkToken, ticketProblem, onticketseen }: {
    passwordMode?: 'setup' | 'reset';
    linkToken: string | null;
    ticketProblem: TicketProblem | null;
    onticketseen?: () => void;
  } = $props();
  const session = useSession();
  let invitation = $state(false);
  let step = $state<AccountStep>('password');
  const invitationForm = session.form;
  const demo = session.demo;
  /** On a demo server the visit comes first; whoever has an account there asks for the ordinary way in. */
  let withAccount = $state(false);
  let signingOut = $state(false);
  let signOutFailed = $state(false);

  const other = $derived(ticketProblem === 'other' && !passwordMode);
  const byInvitation = $derived(invitation && !passwordMode);
  const visiting = $derived($demo && !withAccount && !passwordMode && !ticketProblem);
  const title = $derived(visiting ? DEMO.name
    : passwordMode === 'setup' ? 'Set up your password'
    : passwordMode === 'reset' ? 'Reset your password'
    : other || byInvitation ? 'Sign in to this server'
    : step === 'code' ? 'Check your email'
    : step === 'forgot' ? 'Reset your password'
    : 'Sign in to this server');
  /** Only where the main button signs in. */
  const foot = $derived(!other && !visiting && (byInvitation || (passwordMode ? linkToken !== null : step !== 'forgot')));

  async function signOut() {
    signingOut = true;
    signOutFailed = !(await session.signOut());
    signingOut = false;
  }
</script>

<div class="si-card">
  <div class="si-head">
    <BrandMark size={64} />
    <h1 class="si-title">{title}</h1>
  </div>
  {#if ticketProblem && !passwordMode}
    <div role="status"><SignInMessage>{TICKET_TEXT[ticketProblem]}</SignInMessage></div>
  {/if}
  {#if visiting}
    <p class="si-text about">{DEMO.about}</p>
    <StartVisit label={DEMO.start}>
      {#snippet link()}<button class="si-link" type="button" onclick={() => { withAccount = true; }}>Sign in to this server</button>{/snippet}
    </StartVisit>
  {:else if other}
    {#if signOutFailed}<div role="alert"><SignInMessage>{PROBLEM_TEXT.unreachable}</SignInMessage></div>{/if}
    <div class="si-actions">
      <button class="si-main" type="button" disabled={signingOut} onclick={signOut}>Sign Out</button>
      <div class="si-links">
        <button class="si-link" type="button" disabled={signingOut} onclick={onticketseen}>Stay signed in</button>
      </div>
    </div>
  {:else if byInvitation}
    <SignInForm text="Paste the code the owner made for you under Settings → People → Sign In a New Device.">
      {#snippet link()}
        <button class="si-link" type="button" disabled={$invitationForm.busy} onclick={() => { invitation = false; step = 'password'; }}>Use email and password</button>
      {/snippet}
    </SignInForm>
  {:else}
    <!-- A link's form and the sign-in form share nothing: neither a message nor what was typed. -->
    {#key passwordMode}
      <AccountSignIn {passwordMode} {linkToken} bind:step oninvitation={() => { invitation = true; }} />
    {/key}
  {/if}
  {#if foot}<p class="si-foot">This browser stays signed in for 30 days, or 7 without use.</p>{/if}
</div>

<style>
  /* Auto margins centre the card when there is room and let the screen scroll from the top when there is not. */
  .si-card {
    flex: none;
    margin: auto 0;
  }

  .about {
    text-align: center;
    text-wrap: balance;
  }
</style>
