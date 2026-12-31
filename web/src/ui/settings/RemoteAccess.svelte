<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { OutsideMapping, PutRemoteAccess, RemoteAccess, RemoteCertificate } from '../../lib/sw/api';
  import { describe, type Result } from '../../lib/sw/control';
  import { pageVisible } from '../page-visible';
  import { useSession } from '../session-context';
  import { formatTime } from '../timeline/timezone';
  import { useSettings } from './context';
  import type { RowLine } from './lines';
  import { outsideTestLine } from './server';
  import { NAME_SWITCH_HELP, NAME_SWITCH_TITLE, OUTSIDE_SWITCH_TITLE, PORT_SWITCH_HELP, PORT_SWITCH_TITLE } from './sections';
  import { OWN_NAME_CAPABILITY, ownName } from './own-name';
  import OwnName from './OwnName.svelte';
  import SettingsDialog from '../SettingsDialog.svelte';
  import ConfirmSheet from './ConfirmSheet.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import WatchAway from './WatchAway.svelte';
  import { awayOffered } from './away';

  let { writable, online, copy, copied, status = $bindable() }: {
    writable: boolean;
    online: boolean;
    copy: (value: string) => Promise<void>;
    copied: string | null;
    status: RemoteAccess | null;
  } = $props();

  const session = useSession();
  const { recorder } = session;
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');
  const settings = useSettings();
  const certificateText: Record<RemoteCertificate, string> = {
    disabled: 'Off',
    pending: 'Requesting certificate…',
    ready: 'Ready',
    renewal_failed: 'Renewal failed. The current certificate is still in use.',
    expired: 'Expired. The server will retry.',
    failed: 'Certificate unavailable. The server will retry.',
  };

  const mappingText: Record<OutsideMapping, string> = {
    disabled: 'Off',
    pending: 'Looking for a router mapping…',
    nat_pmp: 'Mapped with NAT-PMP',
    upnp: 'Mapped with UPnP',
    manual: 'Automatic port mapping unavailable',
  };

  /** For browsers once the apps have a way of their own; until then it is the way in for both. */
  const portTitle = $derived($awayOffered ? PORT_SWITCH_TITLE : OUTSIDE_SWITCH_TITLE);

  let writing = $state(false);
  let line = $state.raw<RowLine | null>(null);
  let outsideLine = $state.raw<RowLine | null>(null);
  let testing = $state(false);
  let testError = $state.raw<RowLine | null>(null);
  let code = $state('');
  let codeVersion = 0;
  let rotating = $state(false);
  let rebinding = $state(false);
  let name = $state('');
  let inputCode = $state('');
  let rebindError = $state('');
  let readController: AbortController | undefined;
  let writeController: AbortController | undefined;

  async function read() {
    if (writing || readController) return;
    const controller = new AbortController();
    readController = controller;
    const result = await session.client.remoteAccess(controller.signal);
    if (readController === controller) readController = undefined;
    if (controller.signal.aborted) return;
    if (result.ok) {
      if (!status) line = null;
      if (!result.value.enabled || result.value.version > codeVersion) code = '';
      if (result.value.enabled && rebinding) closeRebind();
      status = result.value;
    } else if (result.kind === 'api' && result.status === 403) {
      void session.checkAccess();
    } else if (!status) {
      line = { tone: 'bad', text: describe(result) };
    }
  }

  $effect(() => {
    if (!online || !pageVisible()) return;
    void read();
    const timer = setInterval(() => { void read(); }, 3_000);
    return () => {
      clearInterval(timer);
      readController?.abort();
      readController = undefined;
    };
  });

  onDestroy(() => writeController?.abort());

  async function write<T>(
    send: (version: number, signal: AbortSignal) => Promise<Result<T>>,
    accept: (value: T, headers: Headers) => void,
    report = (text: string) => { line = { tone: 'bad', text }; },
  ) {
    if (!status || !writable || writing || !settings.canWrite()) return;
    writing = true;
    line = null;
    readController?.abort();
    readController = undefined;
    const controller = new AbortController();
    writeController = controller;
    const result = await send(status.version, controller.signal);
    if (controller.signal.aborted) return;
    writing = false;
    writeController = undefined;
    if (result.ok) {
      accept(result.value, result.headers);
    } else if (result.kind === 'api' && result.status === 403) {
      void session.checkAccess();
    } else if (result.kind === 'api' && result.status === 429) {
      const minutes = Math.max(1, Math.ceil((result.retryAfter ?? 3600) / 60));
      report(`Too many attempts. Try again in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}.`);
    } else {
      report(describe(result));
    }
    void read();
  }

  function change(event: Event & { currentTarget: HTMLInputElement }) {
    if (!status) return;
    const enabled = event.currentTarget.checked;
    event.currentTarget.checked = status.enabled;
    void write(
      (version, signal) => session.client.putRemoteAccess(enabled, version, signal),
      (value) => { status = value; if (!value.enabled) code = ''; },
    );
  }

  function reportOutside(text: string) {
    outsideLine = { tone: 'bad', text };
  }

  function saveOutside(input: PutRemoteAccess) {
    outsideLine = null;
    testError = null;
    void write(
      (version, signal) => session.client.putOutsideAccess(input, version, signal),
      (value) => { status = value; },
      reportOutside,
    );
  }

  async function testOutside() {
    if (!status || !online || !writable || writing || !settings.canWrite()) return;
    testing = true;
    testError = null;
    try {
      await write(
        (_, signal) => session.client.testRemoteAccess(signal),
        () => {},
        (text) => { testError = { tone: 'bad', text }; },
      );
    } finally {
      testing = false;
    }
  }

  function changeOutside(event: Event & { currentTarget: HTMLInputElement }) {
    const enabled = event.currentTarget.checked;
    event.currentTarget.checked = status?.outside?.enabled ?? false;
    saveOutside({ outside_enabled: enabled });
  }

  function changePort(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    saveOutside({ external_port: Number(new FormData(event.currentTarget).get('port')) });
  }

  function recoveryCode(replace: boolean) {
    rotating = false;
    void write(
      (version, signal) => session.client.remoteRecoveryCode(replace, version, signal),
      (value, headers) => {
        codeVersion = Number(headers.get('X-Resource-Version') ?? status?.version);
        if (status) status = { ...status, version: codeVersion };
        code = value.code;
      },
    );
  }

  function closeRebind() {
    if (writing) return;
    rebinding = false;
    name = '';
    inputCode = '';
    rebindError = '';
  }

  function rebind(event: SubmitEvent) {
    event.preventDefault();
    rebindError = '';
    void write(
      (version, signal) => session.client.rebindRemoteAccess({ name, code: inputCode }, version, signal),
      (value) => { status = value.status; codeVersion = value.status.version; code = value.code; closeRebind(); },
      (text) => { rebindError = text; },
    );
  }

  const expiry = $derived(status?.expires_us == null
    ? null
    : `${new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone }).format(status.expires_us / 1_000)}, ${formatTime(status.expires_us, timeZone)}`);
</script>

<SettingsGroup title="Remote access" name="remote-access">
  <WatchAway {writable} {online} />
  <SettingsRow id="spywake-name" title={NAME_SWITCH_TITLE} help={status?.unavailable_reason ?? NAME_SWITCH_HELP} {line}>
    {#snippet control()}
      {#if status?.can_rebind}
        <button type="button" class="nf-btn nf-small" disabled={!writable || writing} onclick={() => { rebinding = true; }}>Use an existing name</button>
      {/if}
      <input type="checkbox" role="switch" class="nf-switch" aria-label={NAME_SWITCH_TITLE}
        checked={status?.enabled ?? false} disabled={!status || !writable || writing || (!status.enabled && Boolean(status.unavailable_reason))} onchange={change} />
    {/snippet}
  </SettingsRow>
  {#if status?.enabled}
    {@const certificate = status.certificate}
    {#if status.url && !status.outside?.enabled}
      {@const url = status.url}
      <SettingsRow id="spywake-address" title={$ownName?.name === undefined ? 'Server address' : 'Automatic address'}>
        {#snippet detail()}<span class="address">{url}</span>{/snippet}
        {#snippet control()}
          <button type="button" class="nf-btn nf-small" onclick={() => copy(url)}>{copied === url ? 'Copied' : 'Copy'}</button>
        {/snippet}
      </SettingsRow>
    {/if}
    {#if $recorder?.info.capabilities.includes(OWN_NAME_CAPABILITY)}
      <OwnName {writable} {online} automatic={status.outside?.url ?? status.url ?? null} {copy} {copied} />
    {/if}
    <SettingsRow id="spywake-certificate" title="HTTPS certificate" help={status.lan_addresses_reported === false ? "No LAN address has been published." : undefined}>
      {#snippet detail()}
        <span aria-live="polite">{certificateText[certificate]}
          {#if expiry} · Expires {expiry}{/if}
        </span>
      {/snippet}
    </SettingsRow>
    {#if code}
      <SettingsRow id="spywake-recovery-code" title="Recovery code" help="Save this in your password manager. It moves this name to another machine.">
        {#snippet detail()}<code class="address" aria-live="polite">{code}</code>{/snippet}
        {#snippet control()}
          <button type="button" class="nf-btn nf-small" onclick={() => copy(code)}>{copied === code ? 'Copied' : 'Copy'}</button>
          <button type="button" class="nf-btn nf-small" onclick={() => { code = ''; }}>Done</button>
        {/snippet}
      </SettingsRow>
    {:else if status.url}
      <SettingsRow title="Recovery code" help="Moves this name to another computer. Save it in your password manager.">
        {#snippet control()}
          {#if status?.recovery_code_pending}
            <button type="button" class="nf-btn nf-small" disabled={!writable || writing} onclick={() => recoveryCode(false)}>Show Recovery Code</button>
          {:else}
            <button type="button" class="nf-btn nf-small" disabled={!writable || writing} onclick={() => { rotating = true; }}>Make New Code…</button>
          {/if}
        {/snippet}
      </SettingsRow>
    {/if}
  {:else if status?.cleanup_pending}
    <SettingsRow title="Removing DNS records…" />
  {/if}
  {#if status?.outside}
    {@const outside = status.outside}
    {@const port = outside.mapped_port ?? outside.external_port}
    <SettingsRow id="spywake-outside" title={portTitle} line={outsideLine}
      help="{$awayOffered ? `${PORT_SWITCH_HELP} ` : ''}People signing in from outside need their password and an emailed code.">
      {#snippet control()}
        <input type="checkbox" role="switch" class="nf-switch" aria-label={portTitle}
          checked={outside.enabled} disabled={!status?.enabled || !writable || writing} onchange={changeOutside} />
      {/snippet}
    </SettingsRow>
    {#if status.enabled}
      <SettingsRow id="spywake-external-port" title="External port"
        help={port === outside.external_port ? undefined : `Your router chose port ${port} instead of ${outside.external_port}.`}>
        {#snippet control()}
          {#key outside.external_port}
            <form class="port" onsubmit={changePort}>
              <input class="nf-field" type="number" name="port" min="1" max="65535" step="1" required
                aria-label="External port" value={outside.external_port} disabled={!writable || writing} />
              <button type="submit" class="nf-btn nf-small" disabled={!writable || writing}>Save</button>
            </form>
          {/key}
        {/snippet}
      </SettingsRow>
    {/if}
    {#if outside.cleanup_warning}
      <SettingsRow id="spywake-router-cleanup" title="Router port" help={outside.cleanup_warning} />
    {/if}
    {#if outside.enabled}
      <SettingsRow id="spywake-port-mapping" title="Router mapping"
        help={(outside.mapping === 'manual' || outside.mapping === 'pending') && outside.forward_to
          ? `Forward external TCP port ${port} to ${outside.forward_to} on the server’s computer.` : undefined}>
        {#snippet detail()}<span aria-live="polite">{mappingText[outside.mapping]}</span>{/snippet}
      </SettingsRow>
      {#if outside.public_address}
        <SettingsRow id="spywake-public-ip" title="Public IP address">
          {#snippet detail()}<span class="address">{outside.public_address}</span>{/snippet}
        </SettingsRow>
      {/if}
      {#if outside.url && outside.public_address}
        {@const url = outside.url}
        <SettingsRow id="spywake-public-url" title="Public address"
          line={testError ?? (outside.last_test ? outsideTestLine(outside.last_test.result, port) : null)}>
          {#snippet detail()}<span class="address">{url}</span>{/snippet}
          {#snippet control()}
            <button type="button" class="nf-btn nf-small" aria-label="Copy public address"
              onclick={() => copy(url)}>{copied === url ? 'Copied' : 'Copy'}</button>
            <button type="button" class="nf-btn nf-small" disabled={!online || !writable || writing || testing}
              aria-busy={testing} onclick={testOutside}>{testing ? 'Testing…' : 'Test'}</button>
          {/snippet}
        </SettingsRow>
      {:else}
        <SettingsRow id="spywake-public-url" title="Public address" help="Publishing the public address…" />
      {/if}
    {/if}
  {/if}
</SettingsGroup>

{#if rotating}
  <ConfirmSheet name="rotate-name-code" title="Make a new recovery code?" confirm="Make New Code"
    onconfirm={() => recoveryCode(true)} oncancel={() => { rotating = false; }}>
    <p>The previous code will stop working.</p>
  </ConfirmSheet>
{/if}

{#if rebinding}
  <SettingsDialog title="Use an existing name" name="rebind-name" onclose={closeRebind}>
    <form onsubmit={rebind}>
      <label>
        Name or HTTPS address
        <input class="nf-field" required bind:value={name} maxlength="128" autocomplete="off" spellcheck={false} data-autofocus />
      </label>
      <label>
        Recovery code
        <input class="nf-field" type="password" required bind:value={inputCode} maxlength="64" autocomplete="off" spellcheck={false} />
      </label>
      {#if rebindError}<p class="error" role="alert">{rebindError}</p>{/if}
      <div class="actions" data-sheet-buttons>
        <button type="button" class="nf-btn" disabled={writing} onclick={closeRebind}>Cancel</button>
        <button type="submit" class="nf-btn nf-main" disabled={!writable || writing} aria-busy={writing}>Use Name</button>
      </div>
    </form>
  </SettingsDialog>
{/if}

<style>
  form, label {
    display: grid;
    gap: var(--sw-2);
  }
  form { gap: var(--sw-4); }
  .port {
    display: flex;
    align-items: center;
    gap: var(--sw-2);
  }
  .port input { width: 7em; }
  .actions { display: flex; gap: var(--sw-2); justify-content: flex-end; }
  .error { color: var(--sw-bad); margin: 0; }
  .address {
    overflow-wrap: anywhere;
    font-family: inherit;
  }
</style>
