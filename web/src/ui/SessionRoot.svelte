<script lang="ts">
  // Holds the one SessionStore for the application and chooses what the window shows from its phase and the route:
  // the brand while loading, a countdown and Retry now when the server cannot be reached, the sign-in screen, or the frame (with
  // the sheet over it once the session has ended).
  import { resetPageMedia, sendCameraText, setBoxSettings, setStillTracks } from '../lib/sw/media-proxy';
  import { mayBeSaved, savedPictures } from './saved-pictures';
  import { deviceSettings } from './device-settings';
  import { cameraTextConfig, type TextSettings } from '../lib/sw/text-overlay-format';
  import { deviceName } from './device-name';
  import BrandMark from './BrandMark.svelte';
  import Frame from './Frame.svelte';
  import { currentRoute, formatRoute, replace, subscribeRoute, type Route } from './router';
  import { SessionStore } from './session';
  import { provideSession } from './session-context';
  import { viewFor } from './session-view';
  import SignedOutSheet from './SignedOutSheet.svelte';
  import { PROBLEM_TEXT, signInAddress, wantedAddress } from './sign-in';
  import { offlineWords } from './link-status';
  import { setTimeFormat } from './time-format';
  import { takeLocalTicket, takePasswordLink, ticketProblem as problemOf, type TicketProblem } from './account-sign-in';
  import ConfirmSheet from './settings/ConfirmSheet.svelte';
  import { passFocus } from './pass-focus';

  const clearFragment = (path: string) => history.replaceState(null, '', path);
  const linkToken = takePasswordLink(location, clearFragment);
  const browserName = () => deviceName(navigator.userAgent, navigator.maxTouchPoints);
  const session = provideSession(new SessionStore({
    deviceName: browserName,
    dropPictures: () => {
      resetPageMedia();
      savedPictures.clear();
    },
    stillTracks: setStillTracks,
    // The box settings go to the page's media worker (and to one started later) while signed in and on every change,
    // from any screen or tab, or from the server's Viewing: the grid's tiles follow them as the camera screen does.
    boxSettings: setBoxSettings,
  }));

  const { recorder, catalog, viewing, health, grants, access, fullSignIn } = session;
  // Every time of day on the page follows the server's time format (CLOCK), as the mirror brings it.
  $effect.pre(() => setTimeFormat($viewing?.value.time_format));
  /** The streams being recorded, as text: the same while only the rest of the cameras' health moves, as it does several times a second. */
  const recorded = $derived([...$health].flatMap(([id, { streams }]) =>
    (['main', 'sub'] as const).filter((stream) => streams[stream].recording === true).map((stream) => `${id} ${stream}`)).join());
  // A tile's saved picture goes as soon as its camera leaves the grid or may no longer be watched, whatever screen is open.
  $effect.pre(() => {
    savedPictures.allow(mayBeSaved($catalog ?? [], $recorder?.session ?? null));
  });
  let sentText = '';
  $effect(() => {
    const cameras: TextSettings['cameras'] = Object.create(null);
    if ($session.phase === 'signed-in' && $access === 'current' && $grants.ready && $recorder) {
      for (const camera of $catalog ?? []) {
        cameras[camera.id] = {
          config: cameraTextConfig(camera.name, camera.textOverlays, $viewing?.value, $recorder.info.timezone),
          recording: (['main', 'sub'] as const).filter((stream) => recorded.split(',').includes(`${camera.id} ${stream}`)),
        };
      }
    }
    const settings = { show: $deviceSettings.showCameraText, cameras };
    const key = JSON.stringify(settings);
    if (key !== sentText) { sentText = key; sendCameraText(settings); }
  });

  let route = $state<Route>(currentRoute());
  let ticketProblem = $state<TicketProblem | null>(null);
  /** A sign-in link is being used: the address it leads to waits for the answer. */
  let redeeming = $state(false);
  let ticketAttempt = 0;
  let returnFocus: Element | null = null;

  const phase = $derived($session.phase);
  const view = $derived(route.screen === 'sign-in' && (phase === 'signed-in' ? route.password || ticketProblem === 'other' : ticketProblem === 'expired')
    ? 'sign-in' : viewFor(phase, route.screen));
  const retrying = $derived($session.phase === 'unreachable' && $session.retrying);
  // Out of reach at start: when the next try starts by itself, counted down in whole seconds.
  const retryAt = $derived($session.phase === 'unreachable' ? $session.retryAt : null);
  let now = $state(Date.now());
  $effect(() => {
    if (view !== 'retry') return;
    now = Date.now();
    const tick = setInterval(() => { now = Date.now(); }, 250);
    return () => clearInterval(tick);
  });
  const words = $derived(offlineWords(retryAt, now));

  function restoreFocus() {
    const target = returnFocus;
    returnFocus = null;
    // After the sheet has gone and the screen behind is no longer inert.
    setTimeout(() => {
      if (target instanceof HTMLElement && target.isConnected && target !== document.body && !target.closest('[inert]')) {
        target.focus();
        return;
      }
      const main = document.querySelector<HTMLElement>('main[data-screen]');
      if (main) {
        main.tabIndex = -1;
        main.focus();
      }
    });
  }

  /** Someone in a session opened from an app met something it may not do: signing out keeps this address. */
  let signingOut = $state(false);
  let signOutFailed = $state(false);
  async function signInFully() {
    signingOut = true;
    signOutFailed = !(await session.signOut());
    signingOut = false;
  }

  function redeemTicket(): boolean {
    const ticket = takeLocalTicket(location, clearFragment);
    if (ticket === null) return false;
    const attempt = ++ticketAttempt;
    ticketProblem = null;
    redeeming = true;
    void session.client.redeemLocalTicket(ticket, browserName()).then(async (result) => {
      if (attempt !== ticketAttempt) return;
      const problem = problemOf(result);
      // Another tab may have changed who this browser is signed in as.
      if (result.ok || problem === 'other' || session.current.phase === 'loading') await session.start();
      if (attempt !== ticketAttempt) return;
      const signedIn = session.current.phase === 'signed-in';
      ticketProblem = problem && !signedIn ? 'expired' : problem === 'other' ? 'other' : null;
      redeeming = false;
    });
    return true;
  }

  $effect(() => subscribeRoute((next) => { route = next; }));

  $effect(() => {
    let previous = session.current.phase;
    // A store subscriber runs as the state changes, before the screen behind turns inert, so the focused element is still known.
    const unsubscribe = session.subscribe((state) => {
      if (state.phase === 'ended' && previous !== 'ended') returnFocus = document.activeElement;
      if (state.phase === 'signed-in' && previous === 'ended') restoreFocus();
      previous = state.phase;
    });
    window.addEventListener('hashchange', redeemTicket);
    if (!redeemTicket()) void session.start();
    return () => {
      ++ticketAttempt;
      window.removeEventListener('hashchange', redeemTicket);
      unsubscribe();
      session.dispose();
    };
  });

  // Signed out, every address shows the sign-in screen and remembers itself in the query; signed in, the sign-in
  // address goes on to the remembered address or the grid. Both replace the history entry, so Back never bounces.
  $effect(() => {
    if (phase === 'signed-out' && route.screen !== 'sign-in') replace(signInAddress(formatRoute(route)), { keepState: true });
    else if (phase === 'signed-out' && ticketProblem === 'other') ticketProblem = null;
    else if (phase === 'signed-in' && route.screen === 'sign-in' && !route.password && !redeeming && ticketProblem !== 'other') {
      ticketProblem = null;
      replace(wantedAddress(route), { arrival: true, keepState: true });
    }
  });
</script>

{#if view === 'brand'}
  <div class="boot" role="status" aria-busy="true">
    <BrandMark size={28} />
    <span class="name">Spywake</span>
  </div>
{:else if view === 'retry'}
  <main class="boot unreachable" data-screen="unreachable">
    <p><b>{words.headline}</b> <span data-unreachable-retry>{words.retry}</span></p>
    <button type="button" class="retry" use:passFocus aria-disabled={retrying} onclick={() => { if (!retrying) session.retry(); }}>Retry now</button>
  </main>
{:else if view === 'sign-in'}
  <Frame {linkToken} {ticketProblem} onticketseen={() => { ticketProblem = null; }} />
{:else}
  <div class="app" inert={view === 'sheet'}>
    <Frame />
  </div>
  {#if view === 'sheet'}
    <SignedOutSheet />
  {:else if $fullSignIn}
    <ConfirmSheet name="full-sign-in" title="Sign in with your password" confirm="Sign Out and Sign In" busy={signingOut}
      onconfirm={signInFully} oncancel={() => { fullSignIn.set(false); }}>
      <p>To change this, sign in with your password. You’ll come back to this page.</p>
      {#if signOutFailed}<p role="alert">{PROBLEM_TEXT.unreachable}</p>{/if}
    </ConfirmSheet>
  {/if}
{/if}

<style>
  .boot {
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sw-5);
    padding: var(--sw-6);
    background: var(--sw-video);
    color: var(--sw-text);
    text-align: center;
  }

  .boot:not(.unreachable) {
    flex-direction: row;
    gap: var(--sw-4);
    font-weight: var(--sw-weight-semibold);
    font-size: var(--sw-size-title);
    letter-spacing: 0.01em;
  }

  .unreachable {
    background: var(--sw-base);
  }

  .unreachable p {
    margin: 0;
    font-size: var(--sw-size-body);
    color: var(--sw-text-2);
  }

  .unreachable b {
    color: var(--sw-text);
    font-weight: var(--sw-weight-semibold);
  }

  .retry {
    min-height: var(--sw-hit-pointer);
    min-width: var(--sw-hit-pointer);
    padding: 0 var(--sw-6);
    border: 0;
    border-radius: var(--sw-r-control);
    background: var(--sw-control);
    color: var(--sw-text);
    font-size: var(--sw-size-small);
    font-weight: var(--sw-weight-medium);
    cursor: pointer;
    touch-action: manipulation;
  }

  .retry[aria-disabled='true'] {
    opacity: 0.35;
    cursor: default;
  }

  .app {
    height: 100%;
  }

  @media (pointer: coarse) {
    .retry {
      min-height: var(--sw-hit-touch);
      min-width: var(--sw-hit-touch);
    }
  }
</style>
