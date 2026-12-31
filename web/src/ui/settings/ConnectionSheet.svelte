<!--
  The Connection form on a camera's page: each stream's address, the management
  address and type, and the login (a pop-up of saved logins, None, or New Login…). The draft is in memory only, built
  from the camera item the sheet opened on; Save sends the whole item with If-Match, and a 412 is always reviewed field
  by field (theirs or yours). The login's password lives only in this sheet: left empty it is left out of the login's
  PUT, so the server keeps the saved one, and it is cleared when the sheet goes. A saved login is reviewed against the
  version the sheet showed; a new login keeps one ID for the whole attempt, so Save again after no
  answer never makes a second. The sheet belongs to its scope (the sign-in and the camera page that opened
  it): when that ends the sheet closes, and a save under way sends nothing more. Cancel and Esc discard
  the draft, asking first only if something was typed.
-->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { Camera, Credential } from '../../lib/sw/api';
  import { useSession } from '../session-context';
  import SettingsDialog from '../SettingsDialog.svelte';
  import { CONNECTION_FIELDS, connectionField, setConnectionField, typedAddress, typedManagement } from './camera-writes';
  import { saveConnection, type LoginPlan, type SavedLogin } from './connection-save';
  import { useSettings } from './context';
  import { FormDraft, type ItemWriter, type Item } from './engine';
  import { actionLine, CHANGED_WHILE_EDITING, outcomeLine, type RowLine as Line } from './lines';
  import RowLine from './RowLine.svelte';
  import type { Scope } from './scope';
  import SheetOffline from './SheetOffline.svelte';

  let { writer, logins, scope, onclose, onsaved }: {
    writer: ItemWriter<Camera>;
    /** The saved logins, by ID, from the mirror. */
    logins: ReadonlyMap<string, Item<Credential>>;
    /** The sheet's own scope, inside the camera page's: it ends when the page goes or the sign-in ends. */
    scope: Scope;
    onclose: () => void;
    /** After a save: whether the camera itself was saved (the server connects to it again), or only its login. */
    onsaved: (camera: boolean) => void;
  } = $props();

  const session = useSession();
  const settings = useSettings();
  const { connection } = settings;
  const DRIVERS = [{ value: 'onvif', label: 'ONVIF' }, { value: 'dahua', label: 'Dahua' }];
  const FIELD_NAMES: Readonly<Record<string, string>> = {
    'endpoints.main': 'Main stream address', 'endpoints.sub': 'Sub stream address', management: 'Management', credential_id: 'Login',
  };

  // The sheet is made for one writer and one scope (the camera's page closes it before another camera opens).
  const sheet = untrack(() => scope);
  const context = sheet.context(settings.engine);
  const draft = new FormDraft<Camera>(untrack(() => writer).begin(), CONNECTION_FIELDS, connectionField, setConnectionField);
  const start = draft.draft;
  let main = $state(start.endpoints.main ?? '');
  let sub = $state(start.endpoints.sub ?? '');
  let driver = $state(start.management?.driver ?? '');
  let url = $state(start.management?.url ?? '');
  /** A saved login's ID, '' for none, or 'new'. */
  let login = $state(start.credential_id ?? '');
  /**
   * Each saved login's newest version this sheet has seen from a read or a PUT's answer. The mirror can lag behind
   * them; `freshest` takes the newer, so an older mirror entry arriving late is never taken for a change.
   */
  const heard = new Map<string, Item<Credential>>();
  function freshest(id: string): Item<Credential> | null {
    const mirrored = logins.get(id) ?? null;
    const read = heard.get(id) ?? null;
    return !read ? mirrored : !mirrored || read.version > mirrored.version ? read : mirrored;
  }
  function remember(id: string, item: Item<Credential>) {
    const was = heard.get(id);
    if (!was || item.version > was.version) heard.set(id, item);
  }
  const freshLogins = (): ReadonlyMap<string, Item<Credential>> => {
    const all = new Map(logins);
    for (const id of heard.keys()) all.set(id, freshest(id)!);
    return all;
  };
  /** The saved login as the sheet showed it, taken when it was shown or chosen: what a change to it is checked against. */
  let seen = $state.raw<Item<Credential> | null>(untrack(() => (start.credential_id ? logins.get(start.credential_id) ?? null : null)));
  let username = $state(untrack(() => seen?.value.username ?? ''));
  let loginName = $state('');
  /** The new login's ID: one for the whole attempt, until it is confirmed saved. */
  let newLogin: string | null = null;
  // The password is only ever here: never in the draft, a line or a review; cleared when the sheet goes.
  let password = $state('');
  let busy = $state(false);
  let line = $state.raw<Line | null>(null);
  let review = $state.raw<{ readonly current: Item<Camera>; readonly rows: ReturnType<typeof draft.review> } | null>(null);
  let choices = $state<Record<string, 'theirs' | 'yours'>>({});
  /** The saved login changed elsewhere since it was shown: its fields now, to choose from (never a password). */
  let loginReview = $state.raw<{ readonly current: Item<Credential> } | null>(null);
  let usernameChoice = $state<'theirs' | 'yours'>('theirs');
  /** A Save that saved the login and not the camera: Try Again sends only the camera's part. */
  let partial = $state(false);

  // The sheet goes with its scope: a sign-in that ends, or the camera page closing.
  const stopFollowing = sheet.onEnd(() => {
    password = '';
    onclose();
  });
  onDestroy(() => {
    stopFollowing();
    password = '';
    draft.close();
    sheet.end();
  });

  // A saved login the mirror didn't have yet when it was chosen (one this sheet just created) is taken when it arrives.
  $effect(() => {
    const id = login;
    const known = logins.get(id);
    untrack(() => {
      if (id && id !== 'new' && !seen && known) seen = known;
    });
  });

  function chooseLogin(next: string) {
    login = next;
    seen = next && next !== 'new' ? freshest(next) : null;
    username = seen?.value.username ?? '';
    password = '';
    loginReview = null;
    if (next === 'new') newLogin ??= crypto.randomUUID();
  }

  /** Puts what the form shows into the draft. */
  function fill() {
    draft.edit('endpoints.main', typedAddress(main));
    draft.edit('endpoints.sub', typedAddress(sub));
    draft.edit('management', typedManagement(driver, url));
    if (login !== 'new') draft.edit('credential_id', login || null);
  }

  const loginEdited = () => login !== '' && login !== 'new' && (username.trim() !== (seen?.value.username ?? '') || password !== '');
  const typed = () => {
    fill();
    return draft.dirty || login === 'new' || loginEdited();
  };

  function cancel() {
    if (busy) return;
    // Asking first only if something was typed: the sheet stays open with a line saying so.
    if (typed() && !discarding) {
      discarding = true;
      return;
    }
    onclose();
  }
  let discarding = $state(false);

  const say = (value: unknown) => (value === null || value === undefined ? 'none' : typeof value === 'object' ? describeManagement(value as Camera['management']) : String(value));
  function describeManagement(management: Camera['management']): string {
    if (!management) return 'none';
    const name = DRIVERS.find((each) => each.value === management.driver)?.label ?? management.driver;
    return `${name} · ${management.url}`;
  }
  const sayField = (key: string, value: unknown) => (key === 'credential_id' && typeof value === 'string' ? logins.get(value)?.value.name ?? 'another login' : say(value));

  /** What Save does with the login. */
  function plan(): LoginPlan | string {
    if (login === 'new') {
      if (!loginName.trim() || !username.trim()) return 'A new login needs a name and a user name.';
      newLogin ??= crypto.randomUUID();
      return { kind: 'new', id: newLogin, name: loginName.trim(), username: username.trim(), password };
    }
    if (loginEdited()) {
      if (!seen) return 'This login isn’t on this server any more. Choose another.';
      return { kind: 'edit', id: login, seen, username: username.trim(), password };
    }
    return { kind: 'keep' };
  }

  /** A login this Save saved: from here it is the camera's login in the form, as the server has it. */
  function took(saved: SavedLogin) {
    remember(saved.id, saved.item);
    login = saved.id;
    seen = saved.item;
    username = saved.item.value.username;
    password = '';
    newLogin = null;
  }

  async function save(event?: SubmitEvent) {
    event?.preventDefault();
    if (busy || !settings.canWrite() || !sheet.alive) return;
    discarding = false;
    line = null;
    fill();
    if (!draft.dirty && login !== 'new' && !loginEdited()) {
      onclose();
      return;
    }
    const login_ = plan();
    if (typeof login_ === 'string') {
      line = { tone: 'bad', text: login_ };
      return;
    }
    busy = true;
    try {
      const result = await saveConnection({
        context, alive: () => sheet.alive, client: session.client, logins: freshLogins, camera: writer, draft, login: login_,
      });
      if (!sheet.alive) return;
      partial = false;
      switch (result.kind) {
        case 'saved':
          onsaved(result.camera);
          onclose();
          return;
        case 'stopped':
          onclose();
          return;
        case 'login-review':
          if (login_.kind === 'edit') remember(login_.id, result.current);
          loginReview = { current: result.current };
          usernameChoice = 'theirs';
          line = { tone: 'slow', text: 'This login was changed on another device while you were editing. Nothing was saved: choose again, then Save.' };
          return;
        case 'login-gone':
          line = { tone: 'bad', text: 'This login was deleted on another device. Nothing was saved: choose another login.' };
          return;
        case 'login-failed':
          line = outcomeLine(result.outcome, { say: (value) => value.username, shown: seen?.value ?? { name: '', username: '' } });
          return;
        case 'new-login-failed':
          line = actionLine(result.made, (item) => `the login “${item.value.name}”`);
          return;
        case 'camera-review':
          if (result.login) took(result.login);
          review = { current: result.current, rows: draft.review(result.current) };
          choices = Object.fromEntries(review.rows.map((row) => [row.key, 'yours' as const]));
          line = { tone: 'slow', text: result.login ? `The login “${result.login.item.value.name}” was saved. ${CHANGED_WHILE_EDITING}` : CHANGED_WHILE_EDITING };
          return;
        case 'camera-unconfirmed':
          // The camera's answer was lost and it couldn't be read: Try Again sends only the camera's part.
          if (result.login) took(result.login);
          partial = true;
          line = {
            tone: 'bad',
            text: result.login
              ? `The login “${result.login.item.value.name}” was saved, but the camera’s change couldn’t be confirmed.`
              : 'The camera’s change couldn’t be confirmed.',
            action: { kind: 'try-again', label: 'Try Again' },
          };
          return;
        case 'camera-failed': {
          if (result.login) took(result.login);
          // A lost answer whose read shows the camera as it was: it simply wasn't changed.
          const why = result.outcome.kind === 'unclear' ? null
            : outcomeLine(result.outcome, { say: (value) => describeManagement(value.management), shown: draft.baseline.value });
          if (result.login) {
            partial = true;
            line = { tone: 'bad', text: `The login “${result.login.item.value.name}” was saved, but the camera wasn’t changed.${why ? ` ${why.text}` : ''}`, action: { kind: 'try-again', label: 'Try Again' } };
          } else if (why) {
            line = why;
          } else {
            partial = true;
            line = { tone: 'bad', text: 'The camera wasn’t changed.', action: { kind: 'try-again', label: 'Try Again' } };
          }
          return;
        }
      }
    } finally {
      busy = false;
    }
  }

  /** Review Changes: take each choice, show the result in the form, and let the person save it. */
  function takeReview() {
    if (!review) return;
    draft.resolve(review.current, choices);
    const value = draft.draft;
    main = value.endpoints.main ?? '';
    sub = value.endpoints.sub ?? '';
    driver = value.management?.driver ?? '';
    url = value.management?.url ?? '';
    if (login !== 'new' && login !== (value.credential_id ?? '')) chooseLogin(value.credential_id ?? '');
    review = null;
    line = null;
  }

  /** The login's review: its fields now become what the form is checked against, with the user name chosen. */
  function takeLoginReview() {
    if (!loginReview) return;
    seen = loginReview.current;
    if (usernameChoice === 'theirs') username = loginReview.current.value.username;
    loginReview = null;
    line = null;
  }
</script>

<SettingsDialog title="Connection" name="connection" onclose={cancel}>
  {#if $connection.down}<SheetOffline />{/if}
  <form onsubmit={save} data-connection-form>
    {#if review}
      <div class="review" data-connection-review>
        <p class="review-lead">Changed on another device while you were editing. Choose what to keep:</p>
        {#each review.rows as row (row.key)}
          <fieldset class="choice" data-review-field={row.key}>
            <legend>{FIELD_NAMES[row.key] ?? row.key}</legend>
            <label><input type="radio" bind:group={choices[row.key]} value="theirs" /> Theirs: {sayField(row.key, row.theirs)}</label>
            <label><input type="radio" bind:group={choices[row.key]} value="yours" /> Yours: {sayField(row.key, row.yours)}</label>
          </fieldset>
        {/each}
        <button type="button" class="btn" onclick={takeReview} data-review-take>Use These</button>
      </div>
    {:else if loginReview}
      {@const current = loginReview.current.value}
      <div class="review" data-login-review>
        <p class="review-lead">The login “{current.name}” was changed on another device while you were editing.{#if password} The password you typed still replaces the saved one when you save.{/if}</p>
        {#if current.username !== username.trim()}
          <fieldset class="choice" data-review-field="username">
            <legend>User name</legend>
            <label><input type="radio" bind:group={usernameChoice} value="theirs" /> Theirs: {current.username}</label>
            <label><input type="radio" bind:group={usernameChoice} value="yours" /> Yours: {username.trim()}</label>
          </fieldset>
        {:else}
          <p class="help" data-login-review-same>Its name and user name are as you see them: {current.name} ({current.username}).</p>
        {/if}
        <button type="button" class="btn" onclick={takeLoginReview} data-login-review-take>Use These</button>
      </div>
    {:else}
      <label class="field">
        <span>Main stream address</span>
        <input type="text" bind:value={main} autocomplete="off" spellcheck="false" placeholder="rtsp://" data-autofocus data-connection-main />
      </label>
      <label class="field">
        <span>Sub stream address</span>
        <input type="text" bind:value={sub} autocomplete="off" spellcheck="false" placeholder="rtsp://" data-connection-sub />
      </label>
      <p class="help">Addresses never hold a user name or password: the login below is sent to the camera.</p>
      <div class="pair">
        <label class="field">
          <span>Camera management</span>
          <select bind:value={driver} data-connection-driver>
            <option value="">None</option>
            {#each DRIVERS as each (each.value)}<option value={each.value}>{each.label}</option>{/each}
          </select>
        </label>
        <label class="field grow">
          <span>Management address</span>
          <input type="text" bind:value={url} autocomplete="off" spellcheck="false" placeholder="https://" disabled={!driver} data-connection-url />
        </label>
      </div>
      <label class="field">
        <span>Login</span>
        <select value={login} onchange={(event) => chooseLogin(event.currentTarget.value)} data-connection-login>
          <option value="">None</option>
          {#each [...logins] as [id, item] (id)}<option value={id}>{item.value.name} ({item.value.username})</option>{/each}
          <option value="new">New Login…</option>
        </select>
      </label>
      {#if login === 'new'}
        <label class="field">
          <span>Login name</span>
          <input type="text" bind:value={loginName} autocomplete="off" data-login-name />
        </label>
      {/if}
      {#if login}
        <div class="pair">
          <label class="field grow">
            <span>User name</span>
            <input type="text" bind:value={username} autocomplete="off" spellcheck="false" data-login-username />
          </label>
          <label class="field grow">
            <span>Password</span>
            <input type="password" bind:value={password} autocomplete="new-password"
              placeholder={login === 'new' ? '' : 'Leave empty to keep it'} data-login-password />
          </label>
        </div>
        {#if login !== 'new'}<p class="help">Changes to this login apply to every camera that uses it. Left empty, the password stays as it is.</p>{/if}
      {/if}
    {/if}
    {#if discarding}<p class="discard" role="status" data-connection-discard>Discard your changes? Cancel again to close without saving.</p>{/if}
    {#if line}<RowLine {line} onaction={() => { if (partial) void save(); }} />{/if}
    <div class="buttons" data-sheet-buttons>
      <button type="button" class="btn" onclick={cancel}>Cancel</button>
      <button type="submit" class="btn main" disabled={busy || !!review || !!loginReview || $connection.down} data-connection-save>Save</button>
    </div>
  </form>
</SettingsDialog>

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: var(--sw-5);
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    min-width: 0;
    font-size: var(--sw-size-small);
    color: var(--sw-text-2);
  }

  .pair {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sw-5);
  }

  .grow {
    flex: 1;
    min-width: 12em;
  }

  input,
  select {
    min-height: var(--sw-hit-pointer);
    padding: 0 var(--sw-4);
    border: 1px solid var(--sw-hairline-strong);
    border-radius: var(--sw-r-control);
    background: var(--sw-raised);
    color: var(--sw-text);
    font: inherit;
    font-size: var(--sw-size-small);
  }

  input[type="text"] {
    font-family: var(--sw-mono);
  }

  input:disabled {
    opacity: 0.5;
  }

  .help,
  .discard {
    margin: calc(-1 * var(--sw-2)) 0 0;
    font-size: var(--sw-size-caption);
    color: var(--sw-text-3);
  }

  .discard {
    color: var(--sw-slow);
  }

  .review {
    display: flex;
    flex-direction: column;
    gap: var(--sw-4);
    font-size: var(--sw-size-small);
  }

  .review-lead {
    margin: 0;
    color: var(--sw-text-2);
  }

  .choice {
    display: flex;
    flex-direction: column;
    gap: var(--sw-2);
    margin: 0;
    padding: var(--sw-4) var(--sw-5);
    border: 1px solid var(--sw-hairline);
    border-radius: var(--sw-r-control);
  }

  .choice legend {
    padding: 0 var(--sw-2);
    color: var(--sw-text-2);
  }

  .choice label {
    display: flex;
    gap: var(--sw-3);
    align-items: center;
    min-height: var(--sw-hit-pointer);
    color: var(--sw-text);
    overflow-wrap: anywhere;
  }

  .choice input {
    min-height: 0;
  }

  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: var(--sw-4);
    margin-top: var(--sw-3);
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
  }

  .review .btn {
    align-self: flex-start;
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn.main {
    border-color: transparent;
    background: var(--sw-accent);
    color: var(--sw-accent-ink);
  }

  @media (pointer: coarse) {
    .btn,
    input,
    select {
      min-height: var(--sw-hit-touch);
    }
  }

  @media (max-width: 699px) {
    .buttons {
      flex-direction: column-reverse;
    }
  }
</style>
