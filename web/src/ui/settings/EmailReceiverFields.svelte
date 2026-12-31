<script lang="ts">
  import type { EmailView } from '../../lib/sw/api';
  import { canKeepEmailCredential, MAIL_SERVICES, SMTP_PRESETS, type EmailDraft } from './email-receiver';

  let { id, draft = $bindable(), saved }: { id: string; draft: EmailDraft; saved?: EmailView | null } = $props();
  const keepsCredential = $derived(canKeepEmailCredential(draft, saved));
  const savedHint = 'Saved; leave empty to keep';
  let preset = $derived(draft.provider === 'other' ? null : SMTP_PRESETS[draft.provider]);
</script>

<label class="nf-label" for={'email-mode-' + id}>Send using</label>
<select id={'email-mode-' + id} class="nf-select" bind:value={draft.mode}>
  <option value="smtp">Your mail account (SMTP)</option>
  <option value="service">A sending service</option>
</select>

{#if draft.mode === 'smtp'}
  <label class="nf-label" for={'email-provider-' + id}>Provider</label>
  <select id={'email-provider-' + id} class="nf-select" bind:value={draft.provider}>
    {#each Object.entries(SMTP_PRESETS) as [value, provider] (value)}
      <option {value}>{provider.label}</option>
    {/each}
    <option value="other">Other</option>
  </select>

  {#if !preset}
    <label class="nf-label" for={'email-host-' + id}>Host</label>
    <input id={'email-host-' + id} class="nf-field" bind:value={draft.host} autocomplete="off" spellcheck="false" />
    <label class="nf-label" for={'email-port-' + id}>Port</label>
    <input id={'email-port-' + id} class="nf-field" type="number" min="1" max="65535" bind:value={draft.port} />
    <label class="nf-label" for={'email-security-' + id}>Security</label>
    <select id={'email-security-' + id} class="nf-select" bind:value={draft.security}>
      <option value="tls">TLS</option>
      <option value="start_tls">STARTTLS</option>
    </select>
  {/if}

  <label class="nf-label" for={'email-account-' + id}>Account address</label>
  <input id={'email-account-' + id} class="nf-field" type="email" bind:value={draft.account} autocomplete="off" spellcheck="false" />
  <label class="nf-label" for={'email-password-' + id}>App password</label>
  <input id={'email-password-' + id} class="nf-field" type="password" placeholder={keepsCredential ? savedHint : saved?.method === 'smtp' ? 'Re-enter the app password' : undefined} bind:value={draft.password} autocomplete="off" spellcheck="false" />
  <p class="nf-note">
    {#if preset}
      <a class="nf-link" href={preset.help} target="_blank" rel="noopener noreferrer">Create an app password</a> for your {preset.label} account.
    {:else}
      Create an app password with your mail provider.
    {/if}
  </p>
  <label class="nf-label" for={'email-smtp-to-' + id}>To address</label>
  <input id={'email-smtp-to-' + id} class="nf-field" type="email" bind:value={draft.smtpTo} autocomplete="off" spellcheck="false"
    placeholder={draft.account.trim() || 'Same as account address'} />
{:else}
  <label class="nf-label" for={'email-service-' + id}>Service</label>
  <select id={'email-service-' + id} class="nf-select" bind:value={draft.service} onchange={() => { draft.apiKey = ''; }}>
    {#each Object.entries(MAIL_SERVICES) as [value, label] (value)}
      <option {value}>{label}</option>
    {/each}
  </select>
  <label class="nf-label" for={'email-api-key-' + id}>API key</label>
  <input id={'email-api-key-' + id} class="nf-field" type="password" placeholder={keepsCredential ? savedHint : undefined} bind:value={draft.apiKey} autocomplete="off" spellcheck="false" />
  <label class="nf-label" for={'email-from-' + id}>From address</label>
  <input id={'email-from-' + id} class="nf-field" type="email" bind:value={draft.from} autocomplete="off" spellcheck="false"
    placeholder="Address on your verified domain" />
  <label class="nf-label" for={'email-to-' + id}>To address</label>
  <input id={'email-to-' + id} class="nf-field" type="email" bind:value={draft.to} autocomplete="off" spellcheck="false" />
  {#if draft.service === 'mailgun'}
    <label class="nf-label" for={'mailgun-domain-' + id}>Sending domain</label>
    <input id={'mailgun-domain-' + id} class="nf-field" bind:value={draft.domain} autocomplete="off" spellcheck="false" />
    <label class="nf-label" for={'mailgun-region-' + id}>Region</label>
    <select id={'mailgun-region-' + id} class="nf-select" bind:value={draft.region}>
      <option value="us">US</option>
      <option value="eu">EU</option>
    </select>
  {/if}
{/if}
