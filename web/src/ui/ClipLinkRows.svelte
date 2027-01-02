<!--
  Clips sent with a link, each with how it stands, Copy Link and End Link…: a person's own in the sheet that makes one,
  everybody's on the Shared links page of Settings. Ending one that works asks once.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { ClipLink } from '../lib/sw/api';
  import { describe } from '../lib/sw/control';
  import { END_TEXT, END_TITLE, endLabel, linkLine, linkTitle, linkWords, type LinkList } from './clip-links';
  import { useSession } from './session-context';
  import ConfirmSheet from './settings/ConfirmSheet.svelte';
  import { isForbidden } from './settings/engine';
  import type { RowLine } from './settings/lines';
  import SettingsRow from './settings/SettingsRow.svelte';
  import './settings/notifications.css';

  let { links, list, who = false }: {
    links: readonly ClipLink[];
    list: LinkList;
    /** Everybody's: each says who made it. */
    who?: boolean;
  } = $props();

  const session = useSession();
  const { connection, recorder } = session;
  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const now = $derived.by(() => { void links; return session.serverNowUs(); });

  let asking = $state.raw<ClipLink | null>(null);
  let busy = $state<string | null>(null);
  let copied = $state<string | null>(null);
  /** What went wrong with one of them here. */
  let said = $state.raw<{ readonly id: string; readonly line: RowLine } | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => clearTimeout(timer));
  // Stopped or ended somewhere else meanwhile.
  $effect(() => { if (asking && !links.some((link) => link.id === asking?.id)) asking = null; });

  async function copy(link: ClipLink) {
    said = null;
    try {
      await navigator.clipboard.writeText(link.link!);
      copied = link.id;
      clearTimeout(timer);
      timer = setTimeout(() => { copied = null; }, 2_000);
    } catch {
      said = { id: link.id, line: { tone: 'bad', text: 'This browser didn’t let the link be copied.' } };
    }
  }

  async function end(link: ClipLink) {
    if (busy) return;
    busy = link.id;
    said = null;
    const result = await session.client.endClipLink(link.id);
    busy = null;
    asking = null;
    if (result.ok || (result.kind === 'api' && result.status === 404)) list.drop(link.id);
    else if (isForbidden(result)) void session.checkAccess();
    else said = { id: link.id, line: { tone: 'bad', text: result.kind === 'network' ? 'The server could not be reached, so nothing was changed. Try again.' : describe(result) } };
  }
</script>

{#each links as link (link.id)}
  <SettingsRow id="link-{link.id}" title={linkTitle(link, now, zone)} help={linkWords(link, now, zone, who)}
    line={said?.id === link.id ? said.line : linkLine(link)}>
    {#snippet control()}
      {#if link.link}
        <button type="button" class="nf-btn nf-small" data-copy-link={link.id} aria-live="polite" onclick={() => copy(link)}>{copied === link.id ? 'Copied' : 'Copy Link'}</button>
      {/if}
      <button type="button" class="nf-btn nf-small" data-end-link={link.id} disabled={$connection.down || busy !== null} aria-busy={busy === link.id}
        onclick={() => { if (link.state === 'ready') asking = link; else void end(link); }}>{endLabel(link)}</button>
    {/snippet}
  </SettingsRow>
{/each}

{#if asking}
  {@const link = asking}
  <ConfirmSheet name="end-link" title={END_TITLE} confirm="End Link" danger busy={busy !== null} onconfirm={() => end(link)} oncancel={() => { asking = null; }}>
    <p>{linkTitle(link, now, zone)}</p>
    <p>{END_TEXT}</p>
  </ConfirmSheet>
{/if}
