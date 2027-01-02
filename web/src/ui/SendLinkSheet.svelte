<!--
  "Send a link…": what to send and for how long, then how far the clip is, then the link, and below it the links this
  person has out. Closing it stops nothing: the server goes on, and the link is in the list the next time.
-->
<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import type { Range } from '../lib/sw/api';
  import { actionKey } from '../lib/sw/control';
  import { spanText, type ExportAbility } from './camera-save';
  import ClipLinkRows from './ClipLinkRows.svelte';
  import {
    clipChoices, copyNote, DAYS, firstChoice, LinkList, MEANWHILE, NOT_EVERYWHERE, PREPARING, readyWords, refusedWords, SEND_NOTE, SEND_TITLE, sentText, shareLink, stillChoice, type ClipSource,
  } from './clip-links';
  import { NOT_RECORDED, hearingAllowed } from './camera-sound';
  import { pageVisible } from './page-visible';
  import { RECORDED_SOUND_CAPABILITY, SEND_SOUND_NOTE, sendSound, sendStarts, someIn, soundsOf, WITH_SOUND } from './recorded-sound';
  import { useSession } from './session-context';
  import { isForbidden } from './settings/engine';
  import Segmented from './settings/Segmented.svelte';
  import SheetOffline from './settings/SheetOffline.svelte';
  import SettingsDialog from './SettingsDialog.svelte';
  import './settings/notifications.css';

  let { source, onclose }: { source: ClipSource; onclose: () => void } = $props();

  const session = useSession();
  const { connection, access, recorder, catalog } = session;
  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const ability = $derived<ExportAbility | null>($recorder
    ? { skipGaps: $recorder.info.capabilities.includes('export.skip_gaps'), limits: $recorder.info.limits } : null);
  const writable = $derived(!$connection.down && $access === 'current');
  /** As the sheet was opened: what is chosen stays the same while it is open. */
  const opened = session.serverNowUs();
  const choices = $derived(clipChoices(source, opened, ability));
  let chosen = $state(untrack(() => firstChoice(choices)));
  let days = $state('7');
  const choice = $derived(stillChoice(choices, chosen));
  // With its sound: at every opening as the camera's microphone is set, and there only where somebody who may hear it has some to send.
  const mayHear = $derived(($recorder?.info.capabilities.includes(RECORDED_SOUND_CAPABILITY) ?? false)
    && hearingAllowed($recorder?.session ?? null, source.cameraId, true, 'playback'));
  const sounds = untrack(() => soundsOf(session, source.cameraId, 'main'));
  const heard = sounds.version;
  const ranges = $derived(choices.flatMap(({ range }) => (range ? [range] : [])));
  $effect(() => { if (mayHear) for (const range of ranges) sounds.want(range); });
  let soundOn = $state(untrack(() => sendStarts($catalog?.find((camera) => camera.id === source.cameraId)?.sound)));
  const sound = $derived.by(() => {
    void $heard;
    return sendSound({ may: mayHear, someInAny: someIn(sounds, ranges).some, someInChosen: choice.range !== null && someIn(sounds, [choice.range]).some, on: soundOn });
  });

  const list = new LinkList(session.client, () => void session.checkAccess());
  const { links } = list;
  $effect(() => { if (!$connection.down && pageVisible()) return list.look(); });
  const now = $derived.by(() => { void $links; return session.serverNowUs(); });

  /** The link made here. Gone from the list, it was ended somewhere else, and another can be made. */
  let madeId = $state<string | null>(null);
  const made = $derived($links?.find((link) => link.id === madeId) ?? null);
  const others = $derived(($links ?? []).filter((link) => link.mine && link.id !== madeId));

  let busy = $state(false);
  let refused = $state.raw<ReturnType<typeof refusedWords> | null>(null);
  /** The same clip asked for again after no answer came keeps its key, so it isn't made twice. */
  let asked: { readonly body: string; readonly key: string } | null = null;
  const gone = new AbortController();

  async function make(range: Range | null) {
    if (!range || busy || !writable) return;
    const withSound = sound.sends && someIn(sounds, [range]).some;
    busy = true;
    refused = null;
    const input = { camera_id: source.cameraId, start_us: range.start_us, end_us: range.end_us, days: Number(days), ...(withSound && { sound: true }) };
    const body = JSON.stringify(input);
    if (asked?.body !== body) asked = { body, key: actionKey() };
    const result = await session.client.sendClip(input, asked.key, gone.signal);
    if (gone.signal.aborted) return;
    busy = false;
    if (!result.ok) {
      if (result.kind === 'api') asked = null;
      refused = refusedWords(result, source.cameraName, range);
      if (isForbidden(result)) void session.checkAccess();
      return;
    }
    asked = null;
    madeId = result.value.id;
    list.add(result.value);
  }

  // The button that was pressed goes as the sheet changes: the focus stays in the sheet, whose keys are its own.
  let body: HTMLElement | undefined = $state();
  $effect(() => {
    void made?.state;
    void tick().then(() => {
      if (body && !body.contains(document.activeElement)) body.querySelector<HTMLElement>('[data-main]:not(:disabled)')?.focus({ preventScroll: true });
    });
  });

  let copied = $state(false);
  let trouble = $state<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => {
    gone.abort();
    clearTimeout(timer);
  });
  async function copy(link: string) {
    trouble = null;
    try {
      await navigator.clipboard.writeText(link);
      copied = true;
      clearTimeout(timer);
      timer = setTimeout(() => { copied = false; }, 2_000);
    } catch {
      trouble = 'This browser didn’t let the link be copied.';
    }
  }
  const shares = typeof navigator !== 'undefined' && typeof navigator.share === 'function';
  async function share(link: string) {
    trouble = await shareLink(link) ? null : 'The link could not be shared. Copy it instead.';
  }
</script>

<SettingsDialog title={SEND_TITLE} name="send-link" {onclose}>
  <div bind:this={body} data-send-state={made?.state ?? 'choosing'}>
    {#if $connection.down}<SheetOffline />{/if}
    {#if made}
      {@const percent = made.total_bytes ? Math.round(100 * made.sent_bytes / made.total_bytes) : 0}
      <p class="state" role="status">
        {#if made.state === 'preparing'}{PREPARING}
        {:else if made.state === 'uploading'}Uploading, {sentText(made.sent_bytes, made.total_bytes)}
        {:else if made.state === 'ready'}{readyWords(made, now, zone)}
        {:else}The link wasn’t made.{/if}
      </p>
      {#if made.state === 'uploading'}
        <div class="bar" role="progressbar" aria-label="Uploading" aria-valuemin="0" aria-valuemax="100" aria-valuenow={percent}><span style:width="{percent}%"></span></div>
      {/if}
      {#if made.problem}<p class="nf-note" class:bad={made.state === 'failed'} class:slow={made.state !== 'failed'}>{made.problem.message}</p>{/if}
      {#if made.state === 'preparing' || made.state === 'uploading'}<p class="nf-note">{MEANWHILE}</p>{/if}
      {#if made.state === 'ready'}
        {#if copyNote(made)}<p class="nf-note plain" data-no-copy>{copyNote(made)}</p>{/if}
        {#if !made.plays_everywhere}<p class="nf-note plain">{NOT_EVERYWHERE}</p>{/if}
        {#if !made.original_ready && !made.problem}<p class="nf-note">The original recording follows, {sentText(made.sent_bytes, made.total_bytes)}. The link works already.</p>{/if}
      {/if}
      {#if trouble}<p class="nf-note bad" role="alert">{trouble}</p>{/if}
      <div class="nf-buttons" data-sheet-buttons>
        {#if made.state === 'ready' && made.link}
          {@const link = made.link}
          <button type="button" class="nf-btn" onclick={onclose}>Done</button>
          {#if shares}<button type="button" class="nf-btn" data-share-link onclick={() => share(link)}>Share…</button>{/if}
          <button type="button" class="nf-btn nf-main" data-main data-copy-made aria-live="polite" onclick={() => copy(link)}>{copied ? 'Copied' : 'Copy Link'}</button>
        {:else if made.state === 'failed'}
          <button type="button" class="nf-btn" onclick={onclose}>Close</button>
          <button type="button" class="nf-btn nf-main" data-main onclick={() => { madeId = null; }}>Try Again</button>
        {:else}
          <button type="button" class="nf-btn nf-main" data-main onclick={onclose}>Close</button>
        {/if}
      </div>
    {:else}
      <span class="nf-label first" id="send-link-what">What to send</span>
      <Segmented name="send-link-what" labelledby="send-link-what" options={choices} value={choice.value} data-send-what
        onchange={(value) => { chosen = value; refused = null; }} />
      <p class="nf-note plain" data-send-span>{choice.range ? `${source.cameraName}, ${spanText(choice.range, now, zone)}` : `${choice.off}.`}</p>
      <span class="nf-label" id="send-link-days">Works for</span>
      <Segmented name="send-link-days" labelledby="send-link-days" options={DAYS} value={days} data-send-days onchange={(value) => { days = value; }} />
      {#if sound.shown}
        <label class="sound" class:off={!sound.works} title={sound.works ? undefined : NOT_RECORDED} data-send-sound>
          <span>{WITH_SOUND}</span>
          <span class="nf-switch-hit">
            <input type="checkbox" role="switch" class="nf-switch" aria-describedby={sound.works ? undefined : 'send-link-sound'} checked={sound.sends} disabled={!sound.works}
              onchange={(event) => { soundOn = event.currentTarget.checked; refused = null; }} />
          </span>
        </label>
        {#if !sound.works}<p class="nf-note plain" id="send-link-sound">{NOT_RECORDED}.</p>{/if}
      {/if}
      <p class="nf-note plain">{SEND_NOTE}</p>
      <p class="nf-note plain" data-send-laws>{SEND_SOUND_NOTE}</p>
      {#if refused}
        {@const { text, offer } = refused}
        <p class="nf-note bad" role="alert" data-send-refused>{text}
          {#if offer}<button type="button" class="nf-link" data-send-part disabled={busy || !writable} onclick={() => make(offer)}>Send the part before, {spanText(offer, now, zone)}</button>{/if}
        </p>
      {/if}
      <div class="nf-buttons" data-sheet-buttons>
        <button type="button" class="nf-btn" data-dialog-cancel onclick={onclose}>Cancel</button>
        <button type="button" class="nf-btn nf-main" data-main data-make-link disabled={!choice.range || busy || !writable} aria-busy={busy} onclick={() => make(choice.range)}>Make Link</button>
      </div>
    {/if}
    {#if others.length}
      <span class="nf-label">Your links</span>
      <div class="nf-group" data-own-links><ClipLinkRows links={others} {list} /></div>
    {/if}
  </div>
</SettingsDialog>

<style>
  .first {
    margin-top: 0;
  }

  .sound {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-top: var(--sw-5);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
  }

  .sound.off {
    color: var(--sw-text-3);
    cursor: default;
  }

  .state {
    margin: 0;
    font-size: var(--sw-size-small);
    line-height: 1.5;
    font-variant-numeric: tabular-nums;
  }

  .bar {
    height: 4px;
    margin: var(--sw-4) 0;
    border-radius: 2px;
    background: var(--sw-control);
    overflow: hidden;
  }

  .bar span {
    display: block;
    height: 100%;
    border-radius: inherit;
    background: var(--sw-accent);
    transition: width 0.4s var(--sw-ease-out);
  }

  .plain {
    color: var(--sw-text-2);
  }

  .bad {
    color: var(--sw-bad-text);
  }

  .slow {
    color: var(--sw-slow);
  }

  .nf-label + :global(.nf-group) {
    overflow: hidden;
  }
</style>
