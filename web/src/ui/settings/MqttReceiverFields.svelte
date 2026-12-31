<script lang="ts">
  import type { MqttView } from '../../lib/sw/api';
  import { keepsMqttPassword, withTls, type MqttDraft } from './mqtt-receiver';

  let { id, draft = $bindable(), saved }: { id: string; draft: MqttDraft; saved?: MqttView | null } = $props();
  const keepsPassword = $derived(keepsMqttPassword(draft, saved));
</script>

<label class="nf-label" for={'mqtt-host-' + id}>Broker</label>
<input id={'mqtt-host-' + id} class="nf-field" data-mqtt-host bind:value={draft.host} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="homeassistant.local" />
<label class="nf-label" for={'mqtt-port-' + id}>Port</label>
<input id={'mqtt-port-' + id} class="nf-field" data-mqtt-port type="number" min="1" max="65535" bind:value={draft.port} />
<div class="nf-group spaced">
  <div class="nf-row">
    <span class="nf-row-text">Encryption<span class="nf-row-help">{draft.tls
      ? 'The broker needs a certificate this server trusts, for the name above.'
      : 'Without it, the password only goes to an address in your home network.'}</span></span>
    <input type="checkbox" role="switch" class="nf-switch" aria-label="Encryption" data-mqtt-tls checked={draft.tls}
      onchange={(event) => { draft = withTls(draft, event.currentTarget.checked); }} />
  </div>
</div>
<label class="nf-label" for={'mqtt-username-' + id}>User name</label>
<input id={'mqtt-username-' + id} class="nf-field" data-mqtt-username bind:value={draft.username} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="Optional" />
<label class="nf-label" for={'mqtt-password-' + id}>Password</label>
<input id={'mqtt-password-' + id} class="nf-field" data-mqtt-password type="password" bind:value={draft.password} autocomplete="off" spellcheck="false"
  placeholder={keepsPassword ? 'Saved; leave empty to keep' : 'Optional'} />
<label class="nf-label" for={'mqtt-topic-' + id}>Topic</label>
<input id={'mqtt-topic-' + id} class="nf-field" data-mqtt-topic bind:value={draft.topic} autocomplete="off" autocapitalize="off" spellcheck="false" />
<label class="nf-label" for={'mqtt-picture-' + id}>Picture topic</label>
<input id={'mqtt-picture-' + id} class="nf-field" data-mqtt-picture bind:value={draft.pictureTopic} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="No pictures" />
{#if draft.pictureTopic.trim()}
  <div class="nf-group spaced">
    <div class="nf-row">
      <span class="nf-row-text">Keep the last picture<span class="nf-row-help">The broker keeps it, so Home Assistant still shows it after a restart.</span></span>
      <input type="checkbox" role="switch" class="nf-switch" aria-label="Keep the last picture" data-mqtt-keep bind:checked={draft.keepPicture} />
    </div>
  </div>
{/if}
<p class="nf-note">Each notification is one JSON message on the topic, sent just after its picture.</p>

<style>
  .spaced {
    margin-top: var(--sw-2);
  }
</style>
