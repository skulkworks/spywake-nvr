<!--
  Importing a settings file: the server's preview first. What changes, the footage that
  goes (from the retention estimate), the blockers in the server's own words, which leave Replace Settings unavailable,
  then the warnings and the logins whose passwords are asked for once the import is done. After a 412 the fresh preview says it was checked again. After an unanswered
  import, Check Again's preview says what importing would change now; when nothing, the sheet offers Done. The file itself is never shown
  or kept here: only the preview's words.
-->
<script lang="ts">
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import type { ImportSummary } from './backup';
  import type { RowLine as Line } from './lines';
  import { estimateLines, incompleteLines } from './retention';
  import RowLine from './RowLine.svelte';
  import SheetOffline from './SheetOffline.svelte';

  let { name, summary, again, busy, checking, unknown, rechecked, line, timeZone, cameraName, onconfirm, oncancel, onagain, ondone }: {
    /** The file's name, as the person picked it. */
    name: string;
    /** The preview in words; null while checking. */
    summary: ImportSummary | null;
    /** Checked again after the server's settings moved (a 412). */
    again: boolean;
    busy: boolean;
    /** The server is checking the file (the preview, or Check Again's). */
    checking: boolean;
    /** Replace Settings got no answer: it isn't known whether the file was imported until Check Again. */
    unknown: boolean;
    /** The preview shown was made by Check Again after an unanswered import. */
    rechecked: boolean;
    /** What the last Replace Settings came to, when it left the sheet open. */
    line: Line | null;
    timeZone: string;
    cameraName: (id: string) => string;
    onconfirm: () => void;
    oncancel: () => void;
    /** Check Again, after an unanswered import. */
    onagain: () => void;
    /** Done, when Check Again found the file matches the server's settings now. */
    ondone: () => void;
  } = $props();

  const { connection, access } = useSession();
  const writable = $derived(!$connection.down && $access === 'current');
  const blocked = $derived(summary?.blocked ?? false);
  const goes = $derived(summary?.retention.kind === 'estimate' ? summary.retention.estimate : null);
  const cameras = $derived(goes ? estimateLines(goes, timeZone) : []);
  const gaps = $derived(goes ? incompleteLines(goes, goes.cameras.length) : []);

  const unavailable = $derived(busy || checking || unknown || blocked || !writable || !summary);
  /** Check Again found nothing to import: Done, not Replace Settings, so no needless write. */
  const matches = $derived(rechecked && !checking && (summary?.matches ?? false));

  function confirmNow() {
    if (unavailable) return;
    onconfirm();
  }
</script>

<SettingsDialog title="Import “{name}”?" name="import" onclose={oncancel}>
  {#if $connection.down}<SheetOffline />{/if}
  {#if checking && unknown}
    <!-- Check Again after an unanswered import: the file may have gone in already. -->
    <p class="lead" role="status" data-import-checking>The server is checking the file against its settings now. With footage to estimate, this can take a minute.</p>
  {:else if checking}
    <p class="lead" role="status" data-import-checking>The server is checking the file against its settings. With footage to estimate, this can take a minute. Nothing has changed.</p>
  {:else if rechecked}
    <p class="lead again" role="status" data-import-rechecked>The server checked the file against its settings now.</p>
  {:else if again}
    <p class="lead again" role="status" data-import-again>The server’s settings changed on another device, so it checked the file again.</p>
  {/if}
  {#if checking}
    <!-- Nothing to show until the server answers. -->
  {:else if summary}
    {#if !rechecked}<p class="lead">Checked by the server against its settings now. Nothing has changed yet.</p>{/if}

    {#if summary.blockers.length}
      <div class="sec">Can’t be imported as it is</div>
      <ul class="blockers" data-import-blockers>
        {#each summary.blockers as blocker, index (index)}<li data-import-blocker>{blocker}</li>{/each}
      </ul>
      <p class="hint">Replace Settings is unavailable until the file or the server is changed so these no longer apply.</p>
    {/if}

    {#if summary.changes.length}
      <div class="sec">What changes</div>
      <div class="group" data-import-changes>
        {#each summary.changes as change (change.id)}
          <div class="row" data-import-change={change.id}><span class="title">{change.title}</span><span class="help">{change.text}</span></div>
        {/each}
      </div>
    {/if}

    {#if goes}
      <div class="sec">Footage that goes</div>
      <div class="group" data-import-retention>
        {#each cameras as camera (camera.cameraId)}
          <div class="row" data-retention-camera={camera.cameraId}>
            <span class="title">{cameraName(camera.cameraId)}</span>
            {#each camera.lines as each, index (index)}<span class="help">{each}</span>{/each}
          </div>
        {/each}
      </div>
      {#each gaps as gap, index (index)}<p class="note slow" data-retention-incomplete><b>Incomplete.</b> {gap}</p>{/each}
      <p class="hint">Deleting starts with the server’s next clean-up passes. An estimate from the server a moment ago. This can’t be undone.</p>
    {:else if summary.retention.kind === 'unknown'}
      <p class="note slow" data-import-retention-unknown>The server couldn’t say what footage this import deletes. Footage older than the file’s limits goes with the next clean-up passes.</p>
    {/if}

    {#each summary.warnings as warning, index (index)}
      <p class="note slow" data-import-warning>{warning}</p>
    {/each}

    {#if summary.passwords.length}
      <div class="sec">Passwords to enter afterwards</div>
      <div class="group" data-import-passwords>
        {#each summary.passwords as login (login.id)}
          <div class="row" data-import-password={login.id}><span class="title">{login.title}</span><span class="help">{login.text}</span></div>
        {/each}
      </div>
    {/if}
  {/if}

  {#if line}<div class="outcome" data-import-outcome><RowLine {line} onaction={() => onagain()} /></div>{/if}

  {#if matches}<p class="hint" data-import-matches>The file matches the server’s settings now, so there’s nothing to import.</p>{/if}

  <div class="buttons" data-sheet-buttons>
    {#if matches}
      <button type="button" class="btn danger" data-autofocus data-import-done onclick={ondone}>Done</button>
    {:else}
      <button type="button" class="btn" data-autofocus data-dialog-cancel onclick={oncancel}>Cancel</button>
      <button type="button" class="btn danger" disabled={unavailable} aria-busy={busy || checking} data-confirm onclick={confirmNow}>
        {busy ? 'Importing…' : checking ? 'Checking…' : 'Replace Settings'}
      </button>
    {/if}
  </div>
</SettingsDialog>

<style>
  .lead {
    margin: 0 0 var(--sw-4);
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  .lead.again {
    color: var(--sw-slow);
  }

  .sec {
    margin: var(--sw-5) 0 var(--sw-3);
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-3);
  }

  .group {
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
    overflow: hidden;
  }

  .row {
    padding: 10px 14px;
  }

  .row + .row {
    border-top: 1px solid var(--sw-hairline);
  }

  .title,
  .help {
    display: block;
  }

  .title {
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .help {
    margin-top: var(--sw-1);
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .blockers {
    margin: 0;
    padding: 10px 14px 10px 30px;
    border-radius: var(--sw-r-card);
    background: rgba(214, 69, 69, 0.1);
    box-shadow: inset 0 0 0 1px rgba(214, 69, 69, 0.35);
    font-size: var(--sw-size-small);
    line-height: 1.45;
  }

  .blockers li + li {
    margin-top: 4px;
  }

  .hint {
    margin: var(--sw-3) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
    color: var(--sw-text-3);
  }

  .note {
    margin: var(--sw-4) 0 0;
    font-size: var(--sw-size-caption);
    line-height: 1.45;
  }

  .note.slow {
    color: var(--sw-slow);
  }

  .outcome {
    margin-top: var(--sw-4);
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
  }

  .btn {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-5);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn.danger {
    border-color: transparent;
    background: var(--sw-danger);
    color: #fff;
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
