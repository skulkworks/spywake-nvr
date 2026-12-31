<!--
  The Remove dialog: asks the server for the count as it opens and says what will be lost, one
  line each, with "At least" and the reason where a part is a lower bound. Remove camera stays disabled until the
  figures are in: there is no removal without them. Cancel is focused (Esc and Enter do it); "Disable instead"
  disables the camera without the disable confirm. A removal always sends If-Match; one that gets no answer is sent
  once more with the same Idempotency-Key, which replays the receipt if the first committed; a 412 keeps the dialog
  open and counts again. Self-contained: give it a camera; `onclose` says what came of it (null for Cancel).
  The count belongs to this sign-in and this dialog; its 403 goes to the access gate. A removal or
  "Disable instead" belongs to this sign-in and to `bind`'s owner (the Cameras page): nothing is sent again, and no
  answer is taken, once either is gone. Cancel, Esc and the scrim always dismiss the dialog, offline
  too; a request already sent goes on, and `onresult` hears what came of it for the camera's row.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { RemovalCount } from '../lib/sw/api';
  import { actionKey } from '../lib/sw/control';
  import type { CatalogCamera } from './cameras';
  import {
    changeCameraState, COUNT_CHANGED, COUNT_FAILED, COUNTING, countLines, countOutOfDate, REMOVE_LEAD, REMOVE_WAY_OUT, removedToast, removeOutcome,
    removeTitle, refusedText, timeoutSignal, type RemoveOutcome, type RemoveResult,
  } from './settings-cameras';
  import { owner, type Bound } from './owner';
  import { useSession } from './session-context';
  import SheetOffline from './settings/SheetOffline.svelte';
  import SettingsDialog from './SettingsDialog.svelte';

  let { camera, onclose, onresult, bind: pageBind }: {
    camera: Pick<CatalogCamera, 'id' | 'name'>;
    onclose: (result: RemoveResult | null) => void;
    /** What came of a request sent before the dialog was dismissed, for the camera's row. */
    onresult?: (result: RemoveResult) => void;
    /** The owner a removal belongs to (the page that lists the camera); this dialog when absent. */
    bind?: () => Bound;
  } = $props();

  const session = useSession();
  const bindDialog = owner(session);
  /** Dismissed while a request was out: what comes of it goes to `onresult`. */
  let dismissed = false;
  const { connection, access } = session;
  const recorder = session.recorder;
  /** Nothing is sent while the event socket is down or access is being checked; Cancel still works. */
  const writable = $derived(!$connection.down && $access === 'current');
  const canSend = () => !get(connection).down && get(access) === 'current';
  const versions = session.cameraVersions;
  const timeZone = $derived($recorder?.info.timezone ?? 'UTC');

  // Each count keeps the camera version it was asked at, and Remove sends that version as its If-Match:
  // the figures shown are the ones the removal is checked against, never a later version's.
  type Count =
    | { readonly kind: 'counting'; readonly version: number | undefined }
    | { readonly kind: 'counted'; readonly value: RemovalCount; readonly version: number | undefined }
    | { readonly kind: 'failed'; readonly version: number | undefined };
  let count = $state.raw<Count>({ kind: 'counting', version: undefined });
  let notice = $state<string | null>(null);
  let busy = $state<'removing' | 'disabling' | null>(null);
  let asked = 0;

  /** Counts again, at the version given (a read of the camera) or else the mirror's. */
  async function countAgain(known?: number) {
    const bound = bindDialog();
    const mine = ++asked;
    const version = known ?? get(versions).get(camera.id);
    count = { kind: 'counting', version };
    if (!bound()) return;
    const result = await session.client.removalCount(camera.id, timeoutSignal());
    if (mine !== asked || !bound()) return;
    count = result.ok ? { kind: 'counted', value: result.value, version } : { kind: 'failed', version };
    // A 403 goes to the one access gate (4.9), like any other refused operation.
    if (!result.ok && result.kind === 'api' && result.status === 403) void session.checkAccess();
  }
  untrack(() => { void countAgain(); });

  // A newer version from the mirror while the dialog is open makes the figures out of date: say so and count again,
  // and Remove waits for the new count. A removal already sent is left to its own answer (a 412 counts again too).
  const liveVersion = $derived($versions.get(camera.id));
  $effect(() => {
    const live = liveVersion;
    untrack(() => {
      if (busy === 'removing' || !countOutOfDate(count.version, live)) return;
      if (count.version !== undefined) notice = COUNT_CHANGED;
      void countAgain();
    });
  });

  const lines = $derived(count.kind === 'counted' ? countLines(count.value, session.serverNowUs(), timeZone) : []);

  /** The dialog's result: closes it, or after it was dismissed goes to the row. */
  function finish(result: RemoveResult) {
    if (dismissed) onresult?.(result);
    else onclose(result);
  }

  async function remove() {
    if (busy || count.kind !== 'counted' || !canSend()) return;
    const version = count.version;
    if (version === undefined) {
      notice = refusedText('this camera’s version isn’t known yet');
      return;
    }
    const bound = (pageBind ?? bindDialog)();
    busy = 'removing';
    notice = null;
    const key = actionKey();
    const match = `"${version}"`;
    const send = async (): Promise<RemoveOutcome> => removeOutcome(await session.client.removeCamera(camera.id, key, match, timeoutSignal()));
    let outcome = await send();
    // No answer: the removal may have committed. The same key again replays its receipt if it did; not while the
    // socket is down or access is being checked (then it stays unconfirmed), and never once its sign-in or owner is gone.
    if (outcome.kind === 'no-answer' && bound() && canSend()) outcome = await send();
    busy = null;
    if (!bound()) return;
    if (outcome.kind === 'forbidden') void session.checkAccess();
    else if (outcome.kind === 'removed') finish({ kind: 'removed', toast: removedToast(camera.name, outcome.removal) });
    else if (outcome.kind === 'no-answer') finish({ kind: 'unconfirmed' });
    else if (dismissed) {
      // Not made; the row says why when the server refused it (a 412 needs no line: the row shows the camera as it is).
      if (outcome.kind === 'refused') onresult?.({ kind: 'refused', line: outcome.line });
    } else if (outcome.kind === 'changed') {
      // A 412: read the camera, since the mirror may not have its new version yet, and count again at that version.
      notice = COUNT_CHANGED;
      const mine = ++asked;
      count = { kind: 'counting', version: undefined };
      const read = await session.client.camera(camera.id).catch(() => null);
      if (mine === asked) void countAgain(read?.ok ? read.value.version : undefined);
    } else notice = outcome.line;
  }

  async function disableInstead() {
    if (busy || !canSend()) return;
    const bound = (pageBind ?? bindDialog)();
    busy = 'disabling';
    const outcome = await changeCameraState(session.client, camera.id, 'disabled', get(versions).get(camera.id));
    busy = null;
    if (!bound()) return;
    if (outcome.kind === 'forbidden') void session.checkAccess();
    else finish({ kind: 'disabled', outcome });
  }

  /** Cancel, Esc or the scrim: always dismisses, offline too. A request already out goes on (`onresult`). */
  function cancel() {
    asked++;
    dismissed = true;
    onclose(null);
  }

  // Enter does what Cancel does, unless another button has the focus (then it presses that one, as buttons do).
  function onkeydown(event: KeyboardEvent) {
    if (event.key !== 'Enter' || (event.target instanceof HTMLElement && event.target.closest('button'))) return;
    event.preventDefault();
    cancel();
  }
</script>

<SettingsDialog title={removeTitle(camera.name)} name="remove" onclose={cancel}>
  <div class="body" {onkeydown} role="presentation" data-remove-state={count.kind}>
    {#if $connection.down}<SheetOffline />{/if}
    <p class="lead">{REMOVE_LEAD}</p>
    {#if notice}<p class="notice" role="status" data-remove-notice>{notice}</p>{/if}
    {#if count.kind === 'counting'}
      <p class="counting" data-remove-counting>{COUNTING}</p>
    {:else if count.kind === 'failed'}
      <p class="failed" data-remove-count-failed>{COUNT_FAILED}</p>
      <p><button type="button" class="btn" data-remove-count-again onclick={() => countAgain()}>Count again</button></p>
    {:else}
      <ul class="lines" data-remove-lines>
        {#each lines as line, i (i)}
          <li data-count-line={line.kind}>{line.text}</li>
        {/each}
      </ul>
    {/if}
    <p class="way-out">{REMOVE_WAY_OUT}</p>
    <div class="buttons">
      <button type="button" class="btn" data-autofocus data-dialog-cancel onclick={cancel}>Cancel</button>
      <button type="button" class="btn" data-remove-disable-instead disabled={busy !== null || !writable} aria-busy={busy === 'disabling'} onclick={disableInstead}>Disable instead</button>
      <button type="button" class="btn danger" data-remove-confirm disabled={busy !== null || count.kind !== 'counted' || !writable} aria-busy={busy === 'removing'} onclick={remove}>
        {busy === 'removing' ? 'Removing…' : 'Remove camera'}
      </button>
    </div>
  </div>
</SettingsDialog>

<style>
  .lead,
  .way-out,
  .counting,
  .failed,
  .notice {
    margin: 0 0 var(--sw-4);
    font-size: var(--sw-size-small);
    line-height: 1.5;
  }

  .lead,
  .way-out,
  .counting {
    color: var(--sw-text-2);
  }

  .notice {
    color: var(--sw-text);
  }

  .failed {
    color: var(--sw-bad);
  }

  .lines {
    margin: 0 0 var(--sw-4);
    padding-left: 1.2em;
    font-size: var(--sw-size-small);
    line-height: 1.5;
  }

  .lines li + li {
    margin-top: var(--sw-1);
  }

  .lines [data-count-line="lower-bound"],
  .lines [data-count-line="quarantine"] {
    color: var(--sw-text-2);
  }

  .buttons {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--sw-3);
    margin-top: var(--sw-5);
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
    cursor: pointer;
    touch-action: manipulation;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  /* The only button in the destructive colour, at the right. */
  .btn.danger {
    border-color: transparent;
    background: var(--sw-danger);
    color: #fff;
    font-weight: var(--sw-weight-semibold);
  }

  @media (pointer: coarse) {
    .btn {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
