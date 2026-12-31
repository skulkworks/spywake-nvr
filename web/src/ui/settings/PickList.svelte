<!--
  A row of the rule sheet that picks several things (Cameras and Zones as checklists): its
  title and what is picked on a button, and under it, while open, "Every camera" (none picked) and a box for each.
  IDs the rule names that aren't offered any more (a removed camera or zone) stay picked and are listed, so nothing is
  dropped unless the person unticks it.
-->
<script lang="ts">
  let { title, name, summary, all, help, options, picked, gone, onchange }: {
    title: string;
    /** For tests: `data-pick`. */
    name: string;
    summary: string;
    /** What none picked means: "Every camera", "Any zone". */
    all?: string;
    help?: string;
    options: readonly { readonly id: string; readonly label: string }[];
    picked: readonly string[];
    /** The words for an ID that isn't offered any more: "Removed camera". */
    gone: string;
    onchange: (ids: string[]) => void;
  } = $props();

  let open = $state(false);
  const listId = `pick-${Math.random().toString(36).slice(2)}`;
  const offered = $derived(new Set(options.map((option) => option.id)));
  const rows = $derived([...options, ...picked.filter((id) => !offered.has(id)).map((id) => ({ id, label: gone }))]);

  function toggle(id: string, on: boolean) {
    const next = on ? [...picked, id] : picked.filter((each) => each !== id);
    onchange(rows.map((row) => row.id).filter((each) => next.includes(each)));
  }
</script>

<div class="nf-row pick" data-pick={name}>
  <span class="nf-row-text">
    {title}
    {#if help}<span class="nf-row-help">{help}</span>{/if}
  </span>
  <button type="button" class="nf-select summary" aria-label={`${title}: ${summary}`} aria-expanded={open} aria-controls={listId} onclick={() => { open = !open; }}>
    {summary}
  </button>
  {#if open}
    <div class="list" id={listId} role="group" aria-label={title}>
      {#if all}
        <label class="item">
          <input type="checkbox" checked={picked.length === 0} disabled={picked.length === 0} onchange={() => onchange([])} />
          <span>{all}</span>
        </label>
      {/if}
      {#each rows as row (row.id)}
        <label class="item" class:gone={!offered.has(row.id)}>
          <input type="checkbox" checked={picked.includes(row.id)} onchange={(event) => toggle(row.id, event.currentTarget.checked)} />
          <span>{row.label}</span>
        </label>
      {/each}
    </div>
  {/if}
</div>

<style>
  .summary {
    max-width: 60%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    text-align: left;
    cursor: pointer;
  }

  .list {
    flex-basis: 100%;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
    gap: 2px var(--sw-4);
    padding: var(--sw-2) 0 var(--sw-1);
  }

  .item {
    display: flex;
    align-items: center;
    gap: var(--sw-3);
    min-height: 30px;
    font-size: var(--sw-size-small);
    cursor: pointer;
  }

  .item input {
    width: 16px;
    height: 16px;
    margin: 0;
    accent-color: var(--sw-accent);
  }

  .item.gone span {
    color: var(--sw-text-3);
  }

  /* A finger's target on a phone layout, whatever the pointer, and under a finger. */
  @media (max-width: 699px), (pointer: coarse) {
    .item {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 699px) {
    .summary {
      max-width: 100%;
    }
  }
</style>
