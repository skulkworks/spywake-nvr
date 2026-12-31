<!--
  Settings → Notifications, bound to the live sign-in: the page (`NotificationsBody`) and every sheet
  it opened belong to the Settings screen's lifetime (the session's sign-in generation as an admin with access current,
  and this section page), which ends on a 401, a sign-out, another person signing in, a demotion or a check of access.
  When it does, the body is made again for the next one, so drafts, receiver secrets, pending actions and Send Test's
  state go with the old body; every writer and action in it belonged to the old lifetime, so nothing started under the
  old sign-in is shown or written under the new one.
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { useSession } from '../session-context';
  import { useSettings } from './context';
  import type { Lifetime } from './engine';
  import NotificationsBody from './NotificationsBody.svelte';
  import type { SectionPageProps } from './pages';

  let props: SectionPageProps = $props();

  const session = useSession();
  const { engine } = useSettings();

  /** Which lifetime the body belongs to: a new one makes a new body. */
  let period = $state(0);
  let life: Lifetime | null = engine.lifetime?.() ?? null;
  let closed = false;
  let stopWatching = watch();

  function watch() {
    // The screen ends its lifetime while working out the next one, so this looks once it has.
    return life?.onEnd(() => { queueMicrotask(follow); }) ?? (() => {});
  }

  function follow() {
    if (closed) return;
    const next = engine.lifetime?.() ?? null;
    if (next === life) return;
    stopWatching();
    life = next;
    period += 1;
    stopWatching = watch();
  }

  const stops = [session.subscribe(follow), session.recorder.subscribe(follow), session.access.subscribe(follow)];
  onDestroy(() => {
    closed = true;
    for (const stop of stops) stop();
    stopWatching();
  });
</script>

{#key period}
  <NotificationsBody {...props} />
{/key}
