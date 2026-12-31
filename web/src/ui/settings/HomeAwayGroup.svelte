<!--
  Settings → Notifications → Home and away: the mode now with its switch, who may switch, and the last switches
  (GET /mode/switches, administrators), read again whenever the mode changes. It is always there; without an
  alert rule that is on it has no switch, and says so. Who may switch opens a sheet with a switch for each person, as on their own page in People;
  once a rule is on and only administrators may switch, the group offers it.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { ModeSwitch } from '../../lib/sw/api';
  import HomeAway from '../HomeAway.svelte';
  import { HOME_AND_AWAY, HOME_AND_AWAY_NOTE, modeLabel, modeUsed, NO_RULE, sinceWords, startsAt, switchLine } from '../house-mode';
  import { useSession } from '../session-context';
  import { sortPeople } from './people';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import WhoCanSwitch from './WhoCanSwitch.svelte';

  const session = useSession();
  const { mode, people, recorder, connection } = session;
  const zone = $derived($recorder?.info.timezone ?? 'UTC');
  const FEW = 3;
  const PAGE = 200;

  let now = $state(session.serverNowUs());
  $effect(() => {
    const state = $mode;
    now = session.serverNowUs();
    const at = state && startsAt(state, now);
    if (!at) return;
    const timer = setTimeout(() => { now = session.serverNowUs(); }, (at - now) / 1000 + 50);
    return () => clearTimeout(timer);
  });

  const everyone = $derived($people ? sortPeople($people.users.values()) : []);
  const may = $derived(everyone.filter((person) => person.value.role === 'admin' || person.value.can_switch_mode));
  const others = $derived(everyone.filter((person) => person.value.role !== 'admin'));
  const offer = $derived($mode !== null && modeUsed($mode.rules) && others.length > 0 && !others.some((person) => person.value.can_switch_mode));
  let choosing = $state(false);

  let switches = $state.raw<readonly ModeSwitch[]>([]);
  let cursor = $state<string | null>(null);
  let all = $state(false);
  let turn = 0;
  onDestroy(() => { turn++; });
  async function read(more: string | null = null) {
    const mine = ++turn;
    const page = await session.client.modeSwitches({ limit: all ? PAGE : FEW, ...(more ? { cursor: more } : {}) });
    if (mine !== turn || !page.ok) return;
    switches = more ? [...switches, ...page.value.items] : page.value.items;
    cursor = page.value.next_cursor ?? null;
  }
  $effect(() => {
    void $mode?.at_us;
    void $mode?.from_us;
    void all;
    if (!$connection.down) void read();
  });
</script>

{#if $mode}
  <div data-settings-row="home-away">
    <SettingsGroup title={HOME_AND_AWAY} name="home-away" footnote={HOME_AND_AWAY_NOTE}>
      <SettingsRow title="Now" help={modeUsed($mode.rules) ? sinceWords($mode, now, zone) : `${sinceWords($mode, now, zone)} ${NO_RULE}`}>
        {#snippet control()}{#if $mode && modeUsed($mode.rules)}<HomeAway place="row" />{/if}{/snippet}
      </SettingsRow>
      <SettingsRow title="Who can switch" help={offer ? 'Only administrators so far. Choose who else of the house may.' : undefined}>
        {#snippet control()}
          <span class="who" data-mode-who>{may.map((person) => person.value.name).join(', ')}</span>
          {#if others.length}<button type="button" class="nf-link" disabled={$connection.down} onclick={() => { choosing = true; }} data-mode-choose>Choose…</button>{/if}
        {/snippet}
      </SettingsRow>
    </SettingsGroup>
  </div>

  {#if switches.length}
    <SettingsGroup title="Last switched" name="mode-switches" footnote={all ? 'The server keeps the switches of the last 90 days. Only administrators see them.' : undefined}>
      {#snippet action()}
        {#if all || cursor}<button type="button" class="nf-link" aria-expanded={all} onclick={() => { all = !all; }} data-mode-all>{all ? 'Show Fewer' : 'Show All'}</button>{/if}
      {/snippet}
      {#each switches as each, i (`${each.at_us}:${i}`)}
        <SettingsRow title={modeLabel(each.mode)} help={switchLine(each, now, zone)} />
      {/each}
      {#if all && cursor}<div class="more"><button type="button" class="nf-link" onclick={() => void read(cursor)}>Show More</button></div>{/if}
    </SettingsGroup>
  {/if}
{/if}

{#if choosing}
  <WhoCanSwitch people={everyone} onclose={() => { choosing = false; }} />
{/if}

<style>
  .who {
    color: var(--sw-text-2);
    font-size: var(--sw-size-small);
  }

  .more {
    padding: var(--sw-4) var(--sw-6);
    border-top: 1px solid var(--sw-hairline);
  }

  @media (max-width: 699px) {
    .who {
      min-width: 0;
      overflow-wrap: anywhere;
    }
  }
</style>
