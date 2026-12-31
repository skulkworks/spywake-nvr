<!--
  A camera's state control: Active, Hidden and Disabled as one segmented control, the current
  one selected. Active ↔ Hidden, and back from Disabled, apply at once: the control shows the choice at once and goes
  back if the server refuses. To Disabled asks first (DisableCameraConfirm). Under it, the line the last change left:
  changed somewhere else (412), refused (the server's message), or unconfirmed, when no answer came: the change may
  still apply, so the line stays until the camera is read again and shows the state chosen: its next mirror change,
  or the page's own read of it once the server answers (a 503 or no answer is no read: it is asked again). What that
  read says goes to `onread`, for the row to show it while the mirror is behind. Give it the
  camera as the row shows it, and `read`, the page's last read of it (whose version may be ahead of the mirror's).
  Its requests, the disable confirm's included, belong to this sign-in and this control: once
  either is gone nothing more is sent and an answer, a 403 included, changes nothing. Dismissing the disable confirm
  doesn't stop a Disable already sent: the control stays busy and its line says what came of it.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import type { CameraState } from '../lib/sw/api';
  import type { CatalogCamera } from './cameras';
  import DisableCameraConfirm from './DisableCameraConfirm.svelte';
  import { cameraRead, changeCameraState, STATE_NAMES, type ChangeOutcome } from './settings-cameras';
  import { owner } from './owner';
  import { plainKey } from './keys';
  import { useSession } from './session-context';

  let { camera, read = undefined, onread }: {
    camera: Pick<CatalogCamera, 'id' | 'name' | 'state'>;
    read?: { readonly state: CameraState; readonly version: number };
    onread?: (read: { readonly state: CameraState; readonly version: number }) => void;
  } = $props();

  /** How long after an unconfirmed change the page reads the camera again, and again while the server does not answer. */
  const READ_AGAIN_MS = 2_000;
  const STATES: readonly CameraState[] = ['active', 'hidden', 'disabled'];

  const session = useSession();
  const bind = owner(session);
  const { connection, access } = session;
  const versions = session.cameraVersions;
  /** Nothing is sent while the event socket is down or this person's access is being checked. */
  const writable = $derived(!$connection.down && $access === 'current');

  /** The state chosen and not yet read back from the mirror: shown at once. */
  let pending = $state<CameraState | null>(null);
  let busy = $state(false);
  let confirming = $state(false);
  /** `wanted`: the state an unconfirmed change asked for; `read`: a read of the camera has come back since (not showing it). */
  let line = $state.raw<{
    readonly kind: Exclude<ChangeOutcome['kind'], 'done' | 'forbidden'>; readonly text: string; readonly version: number | undefined;
    readonly wanted?: CameraState; readonly read?: boolean;
  } | null>(null);
  const shown = $derived(pending ?? camera.state);
  const mirrorVersion = $derived($versions.get(camera.id));
  /** The newest version known, the mirror's or the page's own read: what the next change is checked against. */
  const version = $derived(read && (mirrorVersion === undefined || read.version > mirrorVersion) ? read.version : mirrorVersion);

  // The mirror caught up with the choice.
  $effect(() => {
    if (pending !== null && camera.state === pending && !busy) pending = null;
  });
  // An unconfirmed change's line goes when the camera is read again: its next mirror change...
  $effect(() => {
    const now = mirrorVersion;
    const state = camera.state;
    void state;
    untrack(() => {
      if (line?.kind === 'unconfirmed' && now !== line.version) line = null;
    });
  });
  // ...or the page's own read of it once the server answers: the row shows what it read, and the line goes when that is
  // the state chosen. A read that shows another state leaves the line (the change did not apply, or not yet: the next
  // mirror change settles it), and asks no more.
  $effect(() => {
    if (line?.kind !== 'unconfirmed' || line.read) return;
    const wanted = line.wanted;
    const bound = bind();
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const readAgain = async () => {
      if (stopped || !bound()) return;
      const found = cameraRead(await session.client.camera(camera.id).catch(() => null));
      if (stopped || !bound()) return;
      if (found.kind === 'again') {
        timer = setTimeout(readAgain, READ_AGAIN_MS);
        return;
      }
      if (found.kind === 'read') onread?.({ state: found.state, version: found.version });
      if (found.kind === 'read' && found.state !== wanted) line = line && { ...line, read: true };
      else line = null;
    };
    timer = setTimeout(readAgain, READ_AGAIN_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  });

  function settle(outcome: ChangeOutcome, chosen: CameraState) {
    if (outcome.kind === 'forbidden') {
      // A 403 goes to the one access gate (4.9): Settings hides what this person may no longer change.
      pending = null;
      line = null;
      void session.checkAccess();
      return;
    }
    if (outcome.kind === 'done') {
      line = null;
      pending = camera.state === chosen ? null : chosen;
      return;
    }
    pending = null;
    line = { kind: outcome.kind, text: outcome.line, version: untrack(() => mirrorVersion), wanted: chosen };
  }

  async function choose(next: CameraState) {
    if (busy || next === shown || !writable) return;
    if (next === 'disabled') {
      confirming = true;
      return;
    }
    const bound = bind();
    busy = true;
    line = null;
    pending = next;
    const outcome = await changeCameraState(session.client, camera.id, next, version);
    busy = false;
    if (!bound()) {
      pending = null;
      return;
    }
    settle(outcome, next);
  }

  /** The disable confirm's Disable: sent from here, so its outcome reaches this row even after the sheet is dismissed. */
  async function disable() {
    if (busy || !writable) return;
    const bound = bind();
    busy = true;
    line = null;
    const outcome = await changeCameraState(session.client, camera.id, 'disabled', version);
    busy = false;
    confirming = false;
    if (bound()) settle(outcome, 'disabled');
  }

  // The arrows move between the three; Space and Enter choose.
  function onkeydown(event: KeyboardEvent) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight' && event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
    // An arrow alone: not with a modifier, not a held key's repeat, not while composing.
    if (!plainKey(event, event.key)) return;
    const buttons = [...(event.currentTarget as HTMLElement).querySelectorAll<HTMLButtonElement>('[data-state-option]')];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (at === -1) return;
    event.preventDefault();
    const step = event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 1;
    buttons[(at + step + buttons.length) % buttons.length].focus();
  }

</script>

<div class="control" data-state-control={camera.id} data-state={shown} aria-busy={busy}>
  <div class="segments" role="radiogroup" aria-label="{camera.name}: state" tabindex="-1" {onkeydown}>
    {#each STATES as state (state)}
      <button
        type="button"
        role="radio"
        class="segment"
        aria-checked={shown === state}
        tabindex={shown === state ? 0 : -1}
        data-state-option={state}
        disabled={!writable}
        onclick={() => choose(state)}
      >{STATE_NAMES[state]}</button>
    {/each}
  </div>
  {#if line}
    <p class="line" data-state-line={line.kind} role="status">{line.text}</p>
  {/if}
</div>

{#if confirming}
  <DisableCameraConfirm {camera} {busy} onconfirm={disable} oncancel={() => { confirming = false; }} />
{/if}

<style>
  .control {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: var(--sw-2);
  }

  .segments {
    display: inline-flex;
    padding: 2px;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    box-shadow: inset 0 0 0 1px var(--sw-hairline);
  }

  .segment {
    min-height: calc(var(--sw-hit-pointer) - 4px);
    padding: 0 var(--sw-4);
    border: 0;
    border-radius: calc(var(--sw-r-control) - 2px);
    background: transparent;
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-small);
    cursor: pointer;
    touch-action: manipulation;
  }

  .segment:not(:disabled):is(:hover, :focus-visible) {
    color: var(--sw-text);
  }

  .segment[aria-checked="true"] {
    background: var(--sw-raised);
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
    box-shadow: 0 0 0 1px var(--sw-hairline-strong);
  }

  .line {
    margin: 0;
    max-width: 34ch;
    color: var(--sw-text-2);
    font-size: var(--sw-size-caption);
    text-align: right;
  }

  @media (pointer: coarse) {
    .segment {
      min-height: calc(var(--sw-hit-touch) - 4px);
    }
  }
</style>
