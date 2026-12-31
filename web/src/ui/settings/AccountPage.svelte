<!--
  Settings → Account, for a viewer: what you can see (read-only: the cameras you have a
  grant for that still exist, from `/session`'s grants joined to the catalog), your devices (when each was added and
  when it signs out; Sign Out on the others, which a device's owner may do), and this server's address and time zone.
  The Settings screen's own engine is for admins, so this page's Sign Out has its own: allowed while this person is
  signed in with access current, for this sign-in only.
-->
<script lang="ts">
  import { SOUND_CAPABILITY } from '../camera-sound';
  import { TALK_CAPABILITY } from '../talk';
  import { onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import { grantedCameras } from './device-page';
  import DeviceRows from './DeviceRows.svelte';
  import { Lifetime, type EngineContext } from './engine';
  import { Owner } from './owner';
  import type { SectionPageProps } from './pages';
  import { sortDevices } from './people';
  import SectionPage from './SectionPage.svelte';
  import SettingsGroup from './SettingsGroup.svelte';
  import SettingsRow from './SettingsRow.svelte';
  import './people.css';

  let { section, note }: SectionPageProps = $props();

  const session = useSession();
  const settings = useSettings();
  const { recorder, catalog, people, connection, access } = session;

  // This page's Sign Out: the person's own devices, so not only an admin's. Its lifetime is this sign-in's.
  let life = new Lifetime();
  let generation: number | null = null;
  const allowed = () => session.signInGeneration() !== null && get(access) === 'current';
  function lifetime(): Lifetime {
    const now = allowed() ? session.signInGeneration() : null;
    if (now !== generation || (now === null && life.alive)) {
      life.end();
      generation = now;
      life = new Lifetime();
      if (now === null) life.end();
    }
    return life;
  }
  const engine: EngineContext = { ...settings.engine, allowed, lifetime };
  const owner = new Owner(engine, () => !get(connection).down && allowed() && lifetime().alive);
  onDestroy(() => {
    owner.end();
    life.end();
  });

  const cameras = $derived($recorder ? grantedCameras($recorder.session.grants, $catalog) : []);
  const devices = $derived($people && $recorder ? sortDevices($people.devices.values(), $people.users, $recorder.session.principal_id) : []);
  const hasSound = $derived($recorder?.info.capabilities.includes(SOUND_CAPABILITY) ?? false);
  const hasTalk = $derived($recorder?.info.capabilities.includes(TALK_CAPABILITY) ?? false);
  const timeZone = $derived($recorder?.info.timezone ?? '');
</script>

{#snippet mark(on: boolean, what: string)}
  {#if on}
    <svg class="check" viewBox="0 0 16 16" role="img" aria-label={what}><path d="M3.5 8.5l3 3 6-7" /></svg>
  {:else}
    <span class="none" aria-label="No {what.toLocaleLowerCase('en-GB')}">—</span>
  {/if}
{/snippet}

<SectionPage {section}>
  {#if note}<p class="note" role="status" data-access-line>{note}</p>{/if}

  <SettingsGroup title="What you can see" name="what-you-can-see"
    footnote="An admin of this server decides what you can see. Recordings include the timeline, events and saving clips.">
    <div data-settings-row="what-you-can-see">
      {#if cameras.length}
        <table class="grants" class:four={hasSound && hasTalk} data-grants>
          <thead><tr><th scope="col">Camera</th><th scope="col" class="c">Live</th><th scope="col" class="c">Recordings</th>{#if hasSound}<th scope="col" class="c">Sound</th>{/if}{#if hasTalk}<th scope="col" class="c">Talk</th>{/if}</tr></thead>
          <tbody>
            {#each cameras as camera (camera.id)}
              <tr data-grant={camera.id}>
                <th scope="row">{camera.name}</th>
                <td class="c" data-grant-live={camera.live}>{@render mark(camera.live, 'Live')}</td>
                <td class="c" data-grant-playback={camera.playback}>{@render mark(camera.playback, 'Recordings')}</td>
                {#if hasSound}<td class="c" data-grant-sound={camera.sound}>{@render mark(camera.sound, 'Sound')}</td>{/if}
                {#if hasTalk}<td class="c" data-grant-talk={camera.talk}>{@render mark(camera.talk, 'Talk')}</td>{/if}
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="empty" data-no-grants>No cameras yet.</p>
      {/if}
    </div>
  </SettingsGroup>

  <SettingsGroup title="Your devices" name="your-devices">
    <div data-settings-row="your-devices">
      <DeviceRows {devices} people={$people?.users ?? new Map()} showPerson={false} {owner} />
    </div>
  </SettingsGroup>

  <SettingsGroup title="This server" name="this-server">
    <SettingsRow id="server-address" title="Address">
      {#snippet control()}<span class="val mono" data-server-address>{session.client.origin}</span>{/snippet}
    </SettingsRow>
    <SettingsRow id="server-time-zone" title="Time zone" help="The server’s time zone. Every time in Spywake is shown in it.">
      {#snippet control()}<span class="val" data-server-time-zone>{timeZone}</span>{/snippet}
    </SettingsRow>
  </SettingsGroup>
</SectionPage>

<style>
  .note {
    margin: var(--sw-5) 0 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(217, 164, 65, 0.1);
    box-shadow: inset 0 0 0 1px rgba(217, 164, 65, 0.35);
    font-size: var(--sw-size-small);
    color: var(--sw-text);
  }

  .grants {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--sw-size-small);
  }

  .grants th,
  .grants td {
    padding: 10px var(--sw-6);
    text-align: left;
    font-weight: var(--sw-weight-regular, 400);
  }

  .grants thead th {
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .grants tbody tr {
    border-top: 1px solid var(--sw-hairline);
  }

  .grants tbody th {
    color: var(--sw-text);
    font-weight: var(--sw-weight-medium);
  }

  .grants .c {
    width: 110px;
    text-align: center;
  }

  .check {
    width: 16px;
    height: 16px;
    vertical-align: middle;
    fill: none;
    stroke: var(--sw-accent);
    stroke-width: 1.8;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .none {
    color: var(--sw-text-3);
  }

  .empty {
    margin: 0;
    padding: 14px var(--sw-6);
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .val {
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
    white-space: nowrap;
  }

  .mono {
    font-family: var(--sw-mono);
    font-size: var(--sw-size-caption);
  }

  @media (max-width: 699px) {
    .grants th,
    .grants td {
      padding: 10px 14px;
    }

    .grants .c {
      width: 84px;
    }

    .four .c {
      width: 56px;
      padding-inline: 4px;
    }
  }
</style>
