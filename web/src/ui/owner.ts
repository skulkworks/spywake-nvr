// What a component's requests belong to: the sign-in they were made in (the session's sign-in
// generation, never the identity the signed-out sheet still shows) and the component that made them. A request whose
// sign-in ended or whose component went is dropped before it is sent or sent again, and its answer is ignored: a late
// 403 then starts no access check.
import { onDestroy } from 'svelte';

/** True while the sign-in an operation started in lasts and its component is still there. */
export type Bound = () => boolean;

/**
 * Call while a component is being made. Each operation calls the result when it starts and checks what that returns
 * before every send, resend, read and completion callback.
 */
export function owner(session: { signInGeneration(): number | null }): () => Bound {
  let mounted = true;
  onDestroy(() => { mounted = false; });
  return () => {
    const at = session.signInGeneration();
    return () => mounted && at !== null && session.signInGeneration() === at;
  };
}
