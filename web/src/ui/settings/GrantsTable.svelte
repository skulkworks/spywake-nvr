<!--
  What a person or a key can see: each camera with a Live, a Recordings and, where the server can
  take sound, a Sound checkbox; for a person also Talk, where it can talk through cameras (`talk`: a key never may). On a
  person's page each box saves at once and its row carries the line its last change left; in the New Key sheet the boxes
  are a draft. A box the caller disables (a key can't see more than its person) stays dim. The whole cell is the box's
  label, so a tap anywhere in it toggles the box: at least 44 px on a touch screen, and the whole cell
  however tall its row.
-->
<script lang="ts">
  import type { CatalogCamera } from '../cameras';
  import { SOUND_CAPABILITY } from '../camera-sound';
  import { useSession } from '../session-context';
  import { TALK_CAPABILITY } from '../talk';
  import RowLine from './RowLine.svelte';
  import type { RowLine as Line } from './lines';
  import type { Rights } from './people';

  let { cameras, rights, onchange, disabled, lines, onlineaction, talk = false, name = 'grants' }: {
    cameras: readonly CatalogCamera[];
    rights: (cameraId: string) => Rights;
    /** A box changed; false when the change can't be made now (the box goes back). */
    onchange: (cameraId: string, which: keyof Rights, on: boolean) => boolean | void;
    disabled?: (cameraId: string, which: keyof Rights) => boolean;
    lines?: ReadonlyMap<string, Line>;
    onlineaction?: (cameraId: string, kind: NonNullable<Line['action']>['kind']) => void;
    /** Whether talking can be allowed here. */
    talk?: boolean;
    /** For the page's tests (`data-grants`). */
    name?: string;
  } = $props();

  const { recorder } = useSession();
  const COLUMNS = $derived([['live', 'Live'], ['playback', 'Recordings'],
    ...($recorder?.info.capabilities.includes(SOUND_CAPABILITY) ? [['sound', 'Sound'] as const] : []),
    ...(talk && $recorder?.info.capabilities.includes(TALK_CAPABILITY) ? [['talk', 'Talk'] as const] : [])] as const);
  /** Whether a box can't change now: the caller says so, or there is nothing to see with the sound yet, or not live to talk to. */
  const off = (cameraId: string, which: keyof Rights) => (disabled?.(cameraId, which) ?? false)
    || (which === 'sound' && !rights(cameraId).live && !rights(cameraId).playback)
    || (which === 'talk' && !rights(cameraId).live);

  /** The cameras whose box in a column can change now. */
  const open = (which: keyof Rights) => cameras.filter((camera) => !off(camera.id, which));
  /** A column's own box: ticked when every box that can change is ticked, half when some are. */
  function column(which: keyof Rights) {
    const boxes = open(which);
    const on = boxes.filter((camera) => rights(camera.id)[which]).length;
    return { all: boxes.length > 0 && on === boxes.length, some: on > 0 && on < boxes.length, none: boxes.length === 0 };
  }
  /** Ticks (or clears) every box in a column that differs, one change each, as if each were clicked. */
  function setColumn(which: keyof Rights, on: boolean) {
    for (const camera of open(which)) if (rights(camera.id)[which] !== on) onchange(camera.id, which, on);
  }
</script>

<table class="grants" class:three={COLUMNS.length > 2} class:four={COLUMNS.length > 3} data-grants={name}>
  <thead>
    <tr>
      <th scope="col">Camera</th>
      {#each COLUMNS as [which, label] (which)}
        {@const state = column(which)}
        <th scope="col" class="c">
          <label class="all" class:off={state.none}>
            <input
              type="checkbox"
              class="pp-check"
              aria-label="All cameras: {label}"
              data-grant-all={which}
              checked={state.all}
              indeterminate={state.some}
              disabled={state.none}
              onchange={(event) => setColumn(which, event.currentTarget.checked)}
            />
            <span>{label}</span>
          </label>
        </th>
      {/each}
    </tr>
  </thead>
  <tbody>
    {#each cameras as camera (camera.id)}
      {@const now = rights(camera.id)}
      {@const line = lines?.get(camera.id)}
      <tr data-grant-row={camera.id}>
        <th scope="row">{camera.name}</th>
        {#each COLUMNS as [which, label] (which)}
          <td class="c box">
            <label class="hit" class:off={off(camera.id, which)}>
            <input
              type="checkbox"
              class="pp-check"
              aria-label="{camera.name}: {label}"
              data-grant={which}
              checked={now[which]}
              disabled={off(camera.id, which)}
              onchange={(event) => {
                const box = event.currentTarget;
                if (onchange(camera.id, which, box.checked) === false) box.checked = !box.checked;
              }}
            />
            </label>
          </td>
        {/each}
      </tr>
      {#if line}
        <tr class="line-row" data-grant-line={camera.id}>
          <td colspan={COLUMNS.length + 1}><RowLine {line} onaction={onlineaction ? (kind) => onlineaction(camera.id, kind) : undefined} /></td>
        </tr>
      {/if}
    {:else}
      <tr><td colspan={COLUMNS.length + 1} class="none">No cameras on this server yet.</td></tr>
    {/each}
  </tbody>
</table>

<style>
  .grants {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--sw-size-small);
  }

  th,
  td {
    padding: 8px var(--sw-6);
    text-align: left;
    font-weight: var(--sw-weight-regular);
  }

  thead th {
    padding-top: 10px;
    padding-bottom: 8px;
    font-size: var(--sw-size-micro);
    font-weight: var(--sw-weight-bold);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--sw-text-3);
  }

  .all {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: var(--sw-text-3);
    cursor: pointer;
  }

  .all.off {
    cursor: default;
  }

  tbody tr {
    border-top: 1px solid var(--sw-hairline);
  }

  tbody th {
    color: var(--sw-text);
  }

  .c {
    width: 110px;
    text-align: center;
  }

  /* The label fills its cell however tall a wrapped camera name makes the row; the cell's height
     is its least height, as for any table cell. */
  td.box {
    position: relative;
    height: 36px;
    padding: 0;
  }

  .hit {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    touch-action: manipulation;
  }

  .hit.off {
    cursor: default;
  }

  .line-row {
    border-top: 0;
  }

  .line-row td {
    padding-top: 0;
  }

  .line-row :global(.line) {
    margin-top: 0;
  }

  .none {
    color: var(--sw-text-2);
  }

  @media (max-width: 699px) {
    th,
    td {
      padding: 8px 14px;
    }

    .c {
      width: 84px;
    }

    .three :is(th, td) {
      padding-inline: 8px;
    }

    .three .c {
      width: 68px;
    }

    .four .c {
      width: 56px;
    }

    .four :is(th, td) {
      padding-inline: 5px;
      letter-spacing: 0;
    }

    .four :is(th, td):first-child {
      padding-left: 14px;
    }

    .three .all {
      flex-direction: column;
      gap: 4px;
    }
  }

  @media (pointer: coarse) {
    td.box {
      height: var(--sw-hit-touch);
    }
  }
</style>
