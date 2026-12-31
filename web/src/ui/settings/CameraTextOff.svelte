<!--
  Turning off the clock and the name cameras write into their own video: the button, and its sheet, for one camera on its
  page and for all of them in Viewing. The sheet reads each camera first and lists what it adds; nothing is changed until
  its main button is pressed once. Then the chosen ones are changed one after another (`camera-text-off.ts`), each row
  saying how its camera ended.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import { itemIn } from '../mirror-items';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { cameraWebPage } from './camera-facts';
  import { needsWebPage, offWords, TextOff, turnedOff, working, type OffRow } from './camera-text-off';
  import { useSettings } from './context';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { label, title, cameras, page }: {
    /** The button's words. */
    label: string;
    title: string;
    cameras: readonly { readonly id: string; readonly name: string }[];
    page: { readonly current: () => Scope };
  } = $props();
  const settings = useSettings();
  const { client, entries, health } = useSession();
  const { connection } = settings;

  let sheet = $state.raw<{ readonly scope: Scope; readonly run: TextOff; readonly cameras: typeof cameras } | null>(null);
  let rows = $state.raw<ReadonlyMap<string, OffRow>>(new Map());
  /** The cameras the person took out. */
  let left = $state<Record<string, boolean>>({});
  /** The main button was pressed: the rest is told as results. */
  let sent = $state(false);

  const all = $derived([...rows.values()]);
  const busy = $derived(all.some(working));
  const chosen = $derived((sheet?.cameras ?? []).filter(({ id }) => rows.get(id)?.kind === 'on' && !left[id]).map(({ id }) => id));
  const some = $derived(all.some(({ kind }) => kind === 'on'));
  const many = $derived((sheet?.cameras.length ?? 0) > 1);
  const count = (kind: OffRow['kind']) => all.filter((row) => row.kind === kind).length;
  const cameraCount = (n: number) => `${n} ${n === 1 ? 'camera' : 'cameras'}`;
  const progress = $derived.by(() => {
    if (busy && sent) return 'Turning off, one camera at a time. If you close this, the cameras still waiting are left as they are.';
    if (busy) return many ? `Reading the cameras: ${all.length - all.filter(working).length} of ${all.length}.` : 'Reading the camera.';
    const failed = count('failed') + count('unread');
    if (sent) return `Turned off on ${cameraCount(count('done'))}.${failed ? ` ${cameraCount(failed)} couldn’t be done.` : ''}`;
    if (some) return `${count('done') ? '' : 'Nothing has been changed yet. '}${many ? 'Each' : 'The'} picture may go away for a moment. Footage already recorded keeps its text.`;
    return failed || count('manual') ? 'There is nothing to turn off from here.' : 'It is already off.';
  });

  function open() {
    if (!settings.canWrite()) return;
    const scope = page.current().child();
    const run = new TextOff(scope.context(settings.engine), client, (id) => itemIn(get(entries), 'camera', id)?.version, (next) => {
      if (!scope.alive) return;
      const done = [...next].filter(([id, row]) => row.kind === 'done' && rows.get(id)?.kind !== 'done').map(([id]) => [id, get(health).get(id)] as const);
      if (done.length) turnedOff.update((known) => new Map([...known, ...done]));
      rows = next;
    });
    rows = new Map();
    left = {};
    sent = false;
    sheet = { scope, run, cameras };
    void run.read(cameras.map(({ id }) => id));
  }
  function close() { sheet?.scope.end(); sheet = null; }
  onDestroy(close);

  function apply() {
    if (busy || !chosen.length || !settings.canWrite()) return;
    sent = true;
    void sheet?.run.apply(chosen);
  }
  function again(id: string) {
    if (busy || !settings.canWrite()) return;
    sent = false;
    void sheet?.run.read([id]);
  }
</script>

<button type="button" class="nf-btn" disabled={$connection.down || !cameras.length} onclick={open}>{label}</button>

{#if sheet}
  {@const { cameras } = sheet}
  <SettingsDialog {title} name="text-in-video" onclose={close}>
    {#if $connection.down}<SheetOffline />{/if}
    <p class="progress" role="status">{progress}</p>
    <ul>
      {#each cameras as { id, name } (id)}
        {@const row = rows.get(id) ?? { kind: 'waiting' }}
        {@const webPage = needsWebPage(row) ? cameraWebPage(itemIn($entries, 'camera', id)?.value) : null}
        <li data-text-off={row.kind}>
          <svelte:element this={row.kind === 'on' && many ? 'label' : 'div'} class="what">
            {#if many}
              <span class="mark">
                {#if row.kind === 'on'}
                  <input type="checkbox" checked={!left[id]} disabled={busy} onchange={(event) => { left[id] = !event.currentTarget.checked; }} />
                {:else if row.kind === 'done' || row.kind === 'off'}
                  <svg class:done={row.kind === 'done'} viewBox="0 0 20 20" aria-hidden="true"><path d="M4.5 10.5 8.5 14.5 15.5 6" /></svg>
                {/if}
              </span>
            {/if}
            <span class="text">
              {#if many}<span class="name">{name}</span>{/if}
              <span class="words" class:bad={row.kind === 'failed' || row.kind === 'unread'}>{offWords(row)}</span>
            </span>
          </svelte:element>
          {#if webPage}
            <a class="nf-link sw-link" href={webPage} target="_blank" rel="noopener noreferrer" aria-label="{name}’s web page">Camera’s Web Page</a>
          {:else if row.kind === 'failed' || row.kind === 'unread'}
            <button type="button" class="nf-link sw-link" aria-label="Read {name} again" disabled={busy || $connection.down} onclick={() => again(id)}>Try Again</button>
          {/if}
        </li>
      {/each}
    </ul>
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="nf-btn" onclick={close} data-autofocus>{sent || (!busy && !some) ? 'Close' : 'Cancel'}</button>
      {#if some || (busy && !sent)}
        <button type="button" class="nf-btn nf-main" disabled={busy || !chosen.length || $connection.down} onclick={apply}>{many && !busy ? `Turn Off on ${cameraCount(chosen.length).replace('cam', 'Cam')}` : 'Turn Off'}</button>
      {/if}
    </div>
  </SettingsDialog>
{/if}

<style>
  .progress {
    margin: 0 0 var(--sw-5);
    font-size: var(--sw-size-small);
    line-height: 1.5;
    color: var(--sw-text-2);
  }

  ul {
    margin: 0;
    padding: 0;
    list-style: none;
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-card);
  }

  li {
    display: flex;
    align-items: center;
    gap: var(--sw-5);
    min-height: 48px;
    padding: var(--sw-3) 14px;
    font-size: var(--sw-size-caption);
  }

  li + li {
    border-top: 1px solid var(--sw-hairline);
  }

  .what {
    flex: 1;
    display: flex;
    align-items: center;
    gap: var(--sw-4);
    min-width: 0;
  }

  .mark {
    flex: none;
    display: grid;
    place-items: center;
    width: 18px;
  }

  input {
    width: 16px;
    height: 16px;
    margin: 0;
    accent-color: var(--sw-accent);
  }

  .mark svg {
    width: 16px;
    height: 16px;
    fill: none;
    stroke: var(--sw-text-3);
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .mark .done {
    stroke: var(--sw-live);
  }

  .name {
    display: block;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
  }

  .words {
    display: block;
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .words.bad {
    color: var(--sw-bad-text);
  }

  .nf-link {
    flex: none;
    font-size: var(--sw-size-caption);
    text-decoration: none;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-6);
  }

  @media (pointer: coarse) {
    .nf-link {
      display: inline-flex;
      align-items: center;
      min-height: var(--sw-hit-touch);
    }
  }
</style>
