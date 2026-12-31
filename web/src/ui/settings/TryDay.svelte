<!--
  What a change would have done to a day that has been: in the zones and masks editor, the rule sheet, the confidence sheet (`TryConfidence`) and the model's (`TryModel`). The day is chosen
  where Yesterday is written; then the count with the count as saved, what isn't known, and the events in lists (No
  longer, New, Still in) as pictures with what and when. The owner keeps `DayTrials` and asks; this shows its state. While a newer
  answer is on its way the last one stays, so nothing jumps while an outline is being moved.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import type { Trial, TrialEvent, TrialVerdict } from '../../lib/sw/api';
  import { classNamesMap, classParents } from '../events';
  import { eventHeadline, eventPrimaryClass } from '../events/list-model';
  import { thumbnailsFor } from '../event-thumbs';
  import { useSession } from '../session-context';
  import { formatTime } from '../timeline/timezone';
  import CheckBar from './CheckBar.svelte';
  import { answerWords, askVideo, checkNotes, dayKnown, dayName, dayNotes, daysOf, effectWords, looking, openedOf, rulesWords, tabsOf, VIDEO_GOES_ON, VIDEO_NEEDED, VIDEO_TAKES, zoneNote, type DayTrials, type Opened, type Tried, type TryState } from './try-day';
  import TryShot from './TryShot.svelte';
  import './notifications.css';

  let { tried, state: now, trials, day, yesterday, timeZone, withWhat, waiting = null, ondone = null, onday, onopen }: {
    tried: Tried;
    state: TryState;
    /** What asks: for trying again and for the day's video. */
    trials: DayTrials;
    /** The day tried, `YYYY-MM-DD` in the server's time zone. */
    day: string;
    yesterday: string;
    timeZone: string;
    /** After the day's name: "with this outline". */
    withWhat: string;
    /** Why nothing can be asked now ("Close the outline to see …"), in place of an answer. */
    waiting?: string | null;
    /** Hide; none where the sheet is only for this. */
    ondone?: (() => void) | null;
    onday: (day: string) => void;
    onopen: (event: Opened) => void;
  } = $props();

  const session = useSession();
  const { recorder, catalog, events } = session;
  const parents = $derived(classParents($recorder?.info.classes));
  const names = $derived(classNamesMap($recorder?.info.classes));
  const cameraName = (id: string) => $catalog?.find((camera) => camera.id === id)?.name ?? 'a removed camera';
  const thumbs = $derived(thumbnailsFor($events, session.client.origin));

  const trial = $derived<Trial | null>(waiting ? null : now.kind === 'answer' ? now.trial : now.kind === 'asking' ? now.before : null);
  const answer = $derived(trial ? answerWords(tried, trial, dayName(trial.day, yesterday)) : null);
  /** The oldest day with events, kept while the next answer is on its way. */
  let oldest = $state<string | null>(null);
  $effect(() => { if (trial) oldest = trial.oldest_day ?? null; });
  /** Whether there is anything to list: a look at the video goes by the video, not by when the server looked. */
  const known = $derived(!!trial && (!!trial.check?.whole_day || dayKnown(trial)));
  const ask = $derived(waiting ? null : askVideo(tried, now));
  const days = $derived(daysOf(yesterday, oldest, day));

  // --- The lists ---
  const compared = $derived(trial?.before !== null && trial?.before !== undefined);
  const tabs = $derived(trial && known ? tabsOf(tried, trial) : []);
  let picked = $state<TrialVerdict | null>(null);
  /** The list shown: the one picked while it has something, else the first that has. */
  const verdict = $derived((tabs.find((tab) => tab.verdict === picked && tab.count) ?? tabs.find((tab) => tab.count))?.verdict ?? null);
  const count = $derived(tabs.find((tab) => tab.verdict === verdict)?.count ?? 0);
  const several = $derived((trial?.camera_ids.length ?? 0) > 1);

  const FIRST = 8;
  const PAGE = 200;
  let items = $state.raw<readonly TrialEvent[]>([]);
  let itemsFailed = $state(false);
  let loading = $state(false);
  let turn = 0;
  // A new answer, another list, or more found meanwhile: its first pictures. The ones shown stay until those are here.
  let listed: string | null = null;
  $effect(() => {
    const [id, list] = [trial?.id, verdict];
    void count;
    untrack(() => {
      const mine = ++turn;
      const same = listed === `${id} ${list}`;
      listed = `${id} ${list}`;
      itemsFailed = false;
      if (!id || !list) {
        items = [];
        return;
      }
      void load(id, list, 0, same ? Math.min(Math.max(FIRST, items.length), PAGE) : FIRST, mine);
    });
  });
  $effect(() => () => { turn++; });
  async function load(id: string, list: TrialVerdict, from: number, limit: number, mine: number) {
    loading = true;
    const page = await session.client.trialEvents(id, { verdict: list, from, limit });
    if (mine !== turn) return;
    loading = false;
    if (page.ok) items = from ? [...items, ...page.value.items] : page.value.items;
    else itemsFailed = true;
  }
  function more() {
    if (trial && verdict && !loading) void load(trial.id, verdict, items.length, PAGE, turn);
  }
  const described = $derived(items.map((event) => {
    // An event with only motion has no class: its symbol and name are motion's.
    const about = { kind: event.classes.length ? 'object' : 'motion', classes: event.classes, zone_ids: [] };
    const picture = trial && event.picture ? session.client.trialPicture(trial.id, event.picture) : null;
    return { event, picture, name: eventHeadline(about, names, parents), cls: eventPrimaryClass(about, parents, names), time: formatTime(event.at_us, timeZone) };
  }));
</script>

<section class="try" data-try-day={now.kind} aria-busy={now.kind === 'asking'}>
  <div class="head">
    <h3>
      <select class="nf-select" aria-label="Day" value={day} onchange={(event) => onday(event.currentTarget.value)} data-try-choose>
        {#each days as each (each)}<option value={each}>{dayName(each, yesterday)}</option>{/each}
      </select>
      <span>{withWhat}</span>
    </h3>
    {#if ondone}<button type="button" class="link sw-link" onclick={ondone} data-try-hide>Hide</button>{/if}
  </div>

  <div class="said" aria-live="polite">
    {#if waiting}
      <p class="also" data-try-waiting>{waiting}</p>
    {:else if now.kind === 'failed'}
      <p class="also" data-try-failed>{now.text}{#if now.again}{' '}<button type="button" class="link sw-link" onclick={() => trials.again()} data-try-again>Try Again</button>{/if}</p>
    {:else if answer}
      <p class="answer" data-try-answer>{#if answer.lead}{answer.lead}{' '}{/if}{#if answer.number}<b>{answer.number}</b>{' '}{/if}{answer.text}</p>
    {:else if now.kind === 'video' && tried !== 'zone' && tried !== 'rule'}
      <p class="also" data-try-needs-video>{VIDEO_NEEDED[tried]} {VIDEO_TAKES}</p>
    {:else}
      <p class="also">Working it out…</p>
    {/if}
    {#if trial}
      {#if known}{#each [...effectWords(tried, trial), ...rulesWords(trial)] as words, index (index)}<p class="also" data-try-also>{words}</p>{/each}{/if}
      {#each dayNotes(tried, trial, { timeZone, yesterday, camera: cameraName }) as words, index (index)}<p class="also" data-try-note>{words}</p>{/each}
    {/if}
    {#if ask}<button type="button" class="nf-btn ask" onclick={() => trials.look()} data-try-look>{ask}</button>{/if}
  </div>

  {#if trial?.check && trial.check.total_us}
    <CheckBar {trial} day={dayName(trial.day, yesterday)} onpause={(paused) => void trials.pause(paused)} oncancel={() => trials.cancel()} />
  {/if}
  {#if trial?.check}
    <div class="said">
      {#each checkNotes(trial) as words, index (index)}<p class="help" data-try-check-note>{words}</p>{/each}
      {#if looking(trial)}<p class="help">{VIDEO_GOES_ON}</p>{/if}
    </div>
  {/if}

  {#if trial && verdict}
    {#if compared}
      <div class="tabs" role="group" aria-label="Which events">
        {#each tabs as tab (tab.verdict)}
          <button type="button" aria-pressed={tab.verdict === verdict} disabled={!tab.count} onclick={() => { picked = tab.verdict; }} data-try-tab={tab.verdict}>{tab.label} {tab.count.toLocaleString('en-GB')}</button>
        {/each}
      </div>
    {/if}
    {#if itemsFailed}
      <p class="also">The pictures couldn’t be read.</p>
    {:else}
      <div class="shots" data-try-shots={verdict}>
        {#each described as shot, index (index)}
          <TryShot event={shot.event} name={shot.name} cls={shot.cls} time={shot.time} camera={several ? cameraName(shot.event.camera_id) : null} picture={shot.picture} {thumbs}
            onopen={() => { const opened = openedOf(shot.event, shot.picture); if (opened) onopen(opened); }} />
        {/each}
      </div>
      {#if items.length < count && items.length}
        <button type="button" class="nf-btn all" disabled={loading} onclick={more} data-try-all>{count - items.length > PAGE ? `Show ${PAGE} More` : `Show All ${count.toLocaleString('en-GB')}`}</button>
      {/if}
    {/if}
  {/if}
  {#if trial && tried === 'zone' && dayKnown(trial)}<p class="help" data-try-help>{zoneNote(trial)}</p>{/if}
</section>

<style>
  .try {
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
    min-width: 0;
    padding: var(--sw-5) var(--sw-6) var(--sw-6);
    border-radius: var(--sw-r-card);
    background: var(--sw-raised);
  }

  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sw-4);
  }

  h3 {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sw-2) var(--sw-4);
    min-width: 0;
    margin: 0;
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-semibold);
    color: var(--sw-text-2);
  }

  h3 select {
    font-weight: var(--sw-weight-semibold);
  }

  .link {
    flex: none;
    padding: 0;
    border: 0;
    background: none;
    color: var(--sw-accent-text);
    font: inherit;
    font-size: var(--sw-size-small);
    cursor: pointer;
  }

  .said {
    display: flex;
    flex-direction: column;
    gap: var(--sw-3);
  }

  .answer,
  .also,
  .help {
    margin: 0;
    font-size: var(--sw-size-small);
    line-height: 1.45;
    color: var(--sw-text-2);
  }

  .answer b {
    font-size: 34px;
    line-height: 1.1;
    font-weight: var(--sw-weight-semibold);
    font-variant-numeric: tabular-nums;
    color: var(--sw-text);
  }

  .help {
    font-size: var(--sw-size-caption);
  }

  .tabs {
    display: flex;
    flex-wrap: wrap;
    align-self: flex-start;
    gap: 2px;
    max-width: 100%;
    padding: 2px;
    border-radius: var(--sw-r-control);
    background: var(--sw-chrome);
  }

  .tabs button {
    min-height: 30px;
    padding: 0 var(--sw-5);
    border: 0;
    border-radius: 6px;
    background: none;
    color: var(--sw-text-2);
    font: inherit;
    font-size: var(--sw-size-small);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    cursor: pointer;
  }

  .tabs button[aria-pressed="true"] {
    background: var(--sw-control-hover);
    color: var(--sw-text);
  }

  .tabs button:disabled {
    color: var(--sw-text-3);
    cursor: default;
  }

  .shots {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--sw-5) var(--sw-4);
  }

  .ask,
  .all {
    align-self: flex-start;
  }

  @media (max-width: 699px) {
    .try {
      padding: var(--sw-5) var(--sw-5) var(--sw-6);
    }

    .tabs {
      align-self: stretch;
    }

    .tabs button {
      flex: 1 1 auto;
      padding: 0 var(--sw-3);
    }

    .shots {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }

  @media (max-width: 699px), (pointer: coarse) {
    .tabs button,
    .link,
    h3 select {
      min-height: var(--sw-hit-touch);
    }
  }
</style>
