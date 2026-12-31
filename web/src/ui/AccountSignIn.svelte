<script lang="ts">
  // Signing in with an email address and password, and the steps around it: the code sent by email, asking for a reset
  // link, and choosing a password from a setup or reset link. The card around it draws the title and the foot.
  import { flushSync, onMount, tick, untrack } from 'svelte';
  import { accountFailure, failureField, retrySeconds, tooManyText, type AccountStep } from './account-sign-in';
  import { deviceName } from './device-name';
  import { currentRoute } from './router';
  import { useSession } from './session-context';
  import { WAIT_OVER_TEXT, wantedAddress } from './sign-in';
  import SignInMessage from './SignInMessage.svelte';
  import './sign-in.css';

  let { passwordMode, linkToken, step = $bindable('password'), oninvitation }: {
    passwordMode?: 'setup' | 'reset';
    linkToken: string | null;
    /** Which step is shown, for the card's title. */
    step?: AccountStep;
    oninvitation: () => void;
  } = $props();
  const { client } = useSession();
  const id = $props.id();
  const name = () => deviceName(navigator.userAgent, navigator.maxTouchPoints);
  let form = $state<HTMLFormElement>();
  let email = $state('');
  let password = $state('');
  let revealed = $state(false);
  let code = $state('');
  let challenge = $state('');
  let forgot = $state(false);
  let busy = $state(false);
  let message = $state<{ text: string; kind: 'bad' | 'info'; field: 'password' | 'code' | null } | null>(null);
  /** The pauses the server asked for: signing in and asking for a reset link each have their own. */
  let signInWait = $state({ until: 0, seconds: 0 });
  let forgotWait = $state({ until: 0, seconds: 0 });
  let now = $state(Date.now());
  const current = $derived<AccountStep>(passwordMode ? 'link' : challenge ? 'code' : forgot ? 'forgot' : 'password');
  const wait = $derived(current === 'forgot' ? forgotWait : signInWait);
  const waiting = $derived(wait.until > now);
  // The card counts down every second; a screen reader hears the wait once, and its end.
  const spoken = $derived(waiting ? tooManyText(wait.seconds) : message?.text ?? (wait.until ? WAIT_OVER_TEXT : ''));
  const invalid = (field: 'password' | 'code') => message?.field === field;

  $effect(() => { step = current; });

  /** False once this form is left, so an answer that comes late changes nothing. */
  let here = true;
  onMount(() => {
    void focusField('first');
    return () => { here = false; };
  });

  $effect(() => {
    const until = wait.until;
    if (until <= untrack(() => now)) return;
    const timer = setInterval(() => {
      now = Date.now();
      if (now >= until) clearInterval(timer);
    }, 250);
    return () => clearInterval(timer);
  });

  /** The control that was used is gone or was cleared, so the field to go on with takes the focus. */
  async function focusField(field: 'first' | 'password' | 'code') {
    await tick();
    form?.querySelector<HTMLInputElement>(field === 'first' ? 'input' : `[data-field="${field}"]`)?.focus();
  }

  function startOver(reset: boolean) {
    now = Date.now();
    // A pause that is over was announced once already.
    if (signInWait.until <= now) signInWait = { until: 0, seconds: 0 };
    if (forgotWait.until <= now) forgotWait = { until: 0, seconds: 0 };
    forgot = reset;
    challenge = '';
    code = '';
    password = '';
    revealed = false;
    message = null;
    void focusField('first');
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy || waiting || (current === 'link' && !linkToken)) return;
    const at = current;
    busy = true;
    message = null;
    if (at === 'forgot') forgotWait = { until: 0, seconds: 0 };
    else signInWait = { until: 0, seconds: 0 };
    const action = at === 'link' && linkToken
      ? client.completePassword({ token: linkToken, password, name: name() })
      : at === 'code' ? client.verifySignIn({ challenge, code: code.trim() })
      : at === 'forgot' ? client.forgotPassword(email)
      : client.passwordSignIn({ email, password, name: name() });
    // The password is hidden while it is still in its field: a password manager saves it from there.
    flushSync(() => { revealed = false; });
    code = '';
    const result = await action;
    if (!here) return;
    busy = false;
    if (!result.ok) {
      password = '';
      if (result.kind === 'api' && result.status === 429) {
        now = Date.now();
        const seconds = retrySeconds(result.retryAfter);
        const next = { until: now + 1000 * seconds, seconds };
        if (at === 'forgot') forgotWait = next;
        else signInWait = next;
        void focusField(at === 'password' ? 'password' : 'first');
        return;
      }
      const field = failureField(result, at);
      message = { text: accountFailure(result, at), kind: 'bad', field };
      void focusField(field ?? (at === 'password' ? 'password' : 'first'));
      return;
    }
    if (at === 'forgot') {
      message = { text: 'If that address has an account, you’ll receive a password reset email.', kind: 'info', field: null };
      void focusField('first');
      return;
    }
    if (result.value && 'challenge' in result.value) {
      password = '';
      challenge = result.value.challenge;
      void focusField('first');
      return;
    }
    location.replace(at === 'link' ? '/' : wantedAddress(currentRoute()));
  }
</script>

{#snippet fieldError(field: 'password' | 'code')}
  {#if message && invalid(field)}
    <div id="{id}-{field}-problem" aria-hidden="true"><SignInMessage>{message.text}</SignInMessage></div>
  {/if}
{/snippet}

{#if current === 'link' && !linkToken}
  <SignInMessage>This link is no longer valid. Open the link from your email again or request a new one.</SignInMessage>
  <div class="si-links"><a class="si-link" href="/sign-in">Back to sign in</a></div>
{:else}
  <form class="si-form" method="post" bind:this={form} onsubmit={submit} oninput={() => { message = null; }}>
    <div class="si-fields">
      {#if current === 'password' || current === 'forgot'}
        <div class="si-field">
          <label class="si-label" for="{id}-email">Email</label>
          <div class="si-box">
            <input id="{id}-email" class="si-input" type="email" autocomplete="username" placeholder="you@example.com" bind:value={email} required />
          </div>
        </div>
      {/if}
      {#if current === 'password' || current === 'link'}
        <div class="si-field">
          <label class="si-label" for="{id}-password">{current === 'link' ? 'New password' : 'Password'}</label>
          <div class="si-box">
            <input
              id="{id}-password"
              data-field="password"
              class="si-input"
              type={revealed ? 'text' : 'password'}
              autocomplete={current === 'link' ? 'new-password' : 'current-password'}
              placeholder={current === 'link' ? 'Choose a password' : 'Enter password'}
              autocapitalize="off"
              autocorrect="off"
              spellcheck="false"
              value={password}
              oninput={(event) => { password = event.currentTarget.value; }}
              minlength={current === 'link' ? 10 : undefined}
              aria-invalid={invalid('password')}
              aria-describedby={invalid('password') ? `${id}-password-problem` : current === 'link' ? `${id}-password-note` : undefined}
              required
            />
            <!-- The pointer's press leaves the focus, and a phone's keyboard, where they are. -->
            <button class="si-eye" type="button" aria-label="Show password" title={revealed ? 'Hide password' : 'Show password'} aria-pressed={revealed}
              onmousedown={(event) => event.preventDefault()} onclick={() => { revealed = !revealed; }}>
              <svg viewBox="0 0 20 20" aria-hidden="true">
                <path d="M2.5 10s2.8-5 7.5-5 7.5 5 7.5 5-2.8 5-7.5 5-7.5-5-7.5-5z" /><circle cx="10" cy="10" r="2.3" />
                {#if revealed}<path d="M4 16.5 16 3.5" />{/if}
              </svg>
            </button>
          </div>
          {@render fieldError('password')}
          {#if current === 'link' && !invalid('password')}<p class="si-text" id="{id}-password-note">Use at least 10 characters.</p>{/if}
        </div>
      {:else if current === 'code'}
        <p class="si-text">Enter the six-digit code sent to your email.</p>
        <div class="si-field">
          <label class="si-label" for="{id}-code">Email code</label>
          <div class="si-box">
            <input id="{id}-code" data-field="code" class="si-input si-code sw-num" inputmode="numeric" autocomplete="one-time-code" placeholder="6 digits"
              pattern={'[0-9]{6}'} bind:value={code} aria-invalid={invalid('code')} aria-describedby={invalid('code') ? `${id}-code-problem` : undefined} required />
          </div>
          {@render fieldError('code')}
        </div>
        <p class="si-text">Didn’t get a code? Check your spam folder, or go back and sign in again to send a new one.</p>
      {/if}
    </div>
    {#if waiting || (message && !message.field)}
      <div aria-hidden="true">
        {#if waiting}<SignInMessage kind="wait"><span class="sw-num">{tooManyText(Math.ceil((wait.until - now) / 1000))}</span></SignInMessage>
        {:else if message}<SignInMessage kind={message.kind}>{message.text}</SignInMessage>{/if}
      </div>
    {/if}
    <div class="si-actions">
      <button class="si-main" type="submit" disabled={busy || waiting} aria-busy={busy}>
        {current === 'forgot' ? 'Send reset link' : current === 'link' ? 'Save password and sign in' : current === 'code' ? 'Verify' : 'Sign in'}
      </button>
      <div class="si-links">
        {#if current === 'password'}
          <button class="si-link" type="button" disabled={busy} onclick={oninvitation}>Use an invitation code</button>
          <button class="si-link" type="button" disabled={busy} onclick={() => startOver(true)}>Forgot password?</button>
        {:else if current === 'link'}
          <a class="si-link" href="/sign-in">Back to sign in</a>
        {:else}
          <button class="si-link" type="button" disabled={busy} onclick={() => startOver(false)}>Back to sign in</button>
        {/if}
      </div>
    </div>
    <p class="visually-hidden" role="status">{spoken}</p>
  </form>
{/if}
