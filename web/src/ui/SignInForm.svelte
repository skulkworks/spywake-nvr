<script lang="ts">
  // The one field for an invitation code, shared by the sign-in screen and the signed-out sheet.
  // The code lives only in this field's state; it has no name, so even a form the browser submitted by itself
  // would carry nothing, and it is cleared once an attempt succeeds.
  import { onMount, type Snippet } from 'svelte';
  import { useSession } from './session-context';
  import type { SignInState } from './session';
  import { announcement, PROBLEM_TEXT, RATE_LIMIT_TEXT, waitText } from './sign-in';
  import SignInMessage from './SignInMessage.svelte';
  import './sign-in.css';

  let { text, link }: {
    /** What the code is or where it comes from, above the field. */
    text?: string;
    /** The other way in, under the main button. */
    link: Snippet;
  } = $props();

  const session = useSession();
  const form = session.form;
  const id = $props.id();

  let code = $state('');
  let field: HTMLInputElement;

  const blocked = $derived($form.busy || $form.waitSeconds > 0);
  const refused = $derived($form.problem === 'wrong' || $form.problem === 'used' || $form.problem === 'expired');

  // The visible sentence counts down every second; screen readers hear only `announced`, which changes when a
  // problem appears or clears and when a wait ends.
  let announced = $state('');
  let previous: SignInState = { busy: false, problem: null, waitSeconds: 0 };
  $effect(() => {
    const next = $form;
    const text = announcement(previous, next);
    if (text !== null) announced = text;
    previous = next;
  });

  onMount(() => field.focus());

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (blocked) return;
    const outcome = await session.signIn(code);
    if (outcome.ok) {
      code = '';
      return;
    }
    if (!field.isConnected) return;
    field.focus();
    // A refused code is selected, so the next paste or keystroke replaces it; after a network failure or a wait it stays for another try.
    if (outcome.problem === 'wrong' || outcome.problem === 'used' || outcome.problem === 'expired') field.select();
  }
</script>

<form class="si-form" onsubmit={submit} novalidate>
  <div class="si-fields">
    {#if text}<p class="si-text">{text}</p>{/if}
    <div class="si-field">
      <label class="si-label" for="{id}-code">Invitation code</label>
      <div class="si-box">
        <input
          bind:this={field}
          bind:value={code}
          oninput={() => session.dismissProblem()}
          id="{id}-code"
          class="si-input si-code"
          type="text"
          placeholder="Paste the code"
          aria-invalid={refused}
          aria-describedby={$form.problem ? `${id}-problem` : undefined}
          autocomplete="off"
          autocapitalize="off"
          autocorrect="off"
          spellcheck="false"
          enterkeyhint="go"
        />
      </div>
      <div class="problem" id="{id}-problem" aria-hidden="true">{#if $form.problem === 'rate-limited'}<SignInMessage kind="wait">{RATE_LIMIT_TEXT} <span class="sw-num">{waitText($form.waitSeconds)}</span>.</SignInMessage>{:else if $form.problem}<SignInMessage>{PROBLEM_TEXT[$form.problem]}</SignInMessage>{/if}</div>
    </div>
  </div>
  <div class="si-actions">
    <button class="si-main" type="submit" disabled={blocked} aria-busy={$form.busy}>Sign in</button>
    <div class="si-links">{@render link()}</div>
  </div>
  <p class="visually-hidden" aria-live="polite" aria-atomic="true">{announced}</p>
</form>

<style>
  /* Always there, so its words can be described before they come; without them it takes no room. */
  .problem:empty {
    display: none;
  }
</style>
