<!--
  Who can switch between Home and Away: a switch for each person, saved at once as on their own page in People.
  Administrators always can.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { User } from '../../lib/sw/api';
  import { versionTag } from '../../lib/sw/control';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { ItemWriter, type Item } from './engine';
  import type { RowLine } from './lines';
  import { useOwner } from './owner';
  import { PEOPLE_REFUSALS, putUserBody, saveRow, switchModeChange, switchModeSay, userFields, type Held } from './people';
  import SettingsRow from './SettingsRow.svelte';

  let { people, onclose }: { people: readonly Held<User>[]; onclose: () => void } = $props();

  const session = useSession();
  const owner = useOwner();
  const { connection } = session;
  let lines = $state.raw<Readonly<Record<string, RowLine | null>>>({});
  /** What each person's switch shows once it was pressed: what the server said last, with the presses still out. */
  let shown = $state.raw<Readonly<Record<string, boolean>>>({});
  const writers = new Map<string, ItemWriter<User>>();
  const show = (id: string) => { shown = { ...shown, [id]: Boolean(writers.get(id)?.shown?.value.can_switch_mode) }; };
  // What another device changed shows too.
  $effect(() => {
    void people;
    untrack(() => { for (const id of writers.keys()) { writerFor(id); show(id); } });
  });

  function writerFor(id: string): ItemWriter<User> {
    const held = (): Item<User> | null => {
      const now = get(session.people)?.users.get(id);
      return now ? { version: now.version, value: now.value } : null;
    };
    const known = writers.get(id);
    if (known) {
      const now = held();
      if (now) known.observe(now);
      return known;
    }
    const writer = new ItemWriter<User>({
      target: { key: `user/${id}`, href: `/settings/people/${id}`, pages: ['/settings/people', `/settings/people/${id}`], setting: 'Can switch Home and Away', name: held()?.value.name },
      read: (signal) => session.client.user(id, signal),
      write: (value, version, signal) => session.client.putUser(id, putUserBody(value), { match: versionTag(version) }, signal),
      fields: userFields,
      mirrored: held,
    }, owner.engine, held());
    writers.set(id, writer);
    return writer;
  }

  /** Whether it is being saved. */
  function set(id: string, on: boolean, retry = false): boolean {
    if (!owner.canWrite()) return false;
    const writer = writerFor(id);
    if (!writer.item) return false;
    void saveRow(writer, { ...switchModeChange(on), retry }, {
      say: switchModeSay, line: (line) => { lines = { ...lines, [id]: line }; }, changed: () => show(id), words: PEOPLE_REFUSALS,
    });
    return true;
  }
</script>

<SettingsDialog title="Who can switch" name="who-can-switch" {onclose}>
  <p class="nf-note">Administrators always can. Everybody who is signed in sees whether it is Home or Away.</p>
  <div class="nf-group spaced">
    {#each people as person (person.id)}
      {@const admin = person.value.role === 'admin'}
      <SettingsRow title={person.value.name} help={admin ? 'Administrator' : undefined} line={lines[person.id] ?? null}
        onlineaction={() => { set(person.id, !person.value.can_switch_mode, true); }}>
        {#snippet control()}
          <label class="nf-switch-hit"><input type="checkbox" role="switch" class="nf-switch" aria-label={person.value.name} disabled={admin || $connection.down}
            checked={admin || (shown[person.id] ?? person.value.can_switch_mode ?? false)} data-mode-person={person.id}
            onchange={(event) => {
              const box = event.currentTarget;
              if (!set(person.id, box.checked)) box.checked = !box.checked;
            }} /></label>
        {/snippet}
      </SettingsRow>
    {/each}
  </div>
  <div class="nf-buttons"><button type="button" class="nf-btn nf-main" onclick={onclose}>Done</button></div>
</SettingsDialog>

<style>
  .spaced {
    margin-top: var(--sw-4);
  }
</style>
