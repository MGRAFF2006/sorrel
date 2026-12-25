import { createResource, Show } from 'solid-js';
import { createAction } from '../action.ts';
import { ApiError, apiPost } from '../api.ts';
import { Loading } from '../components/ui.tsx';

/**
 * The token of an opened invitation link (`/invite#…`), or null on other pages.
 * It is taken out of the address bar and the history at once.
 */
export function takeInviteToken(): string | null {
  if (typeof window === 'undefined' || window.location.pathname !== '/invite') return null;
  const token = window.location.hash.slice(1);
  if (token) window.history.replaceState(null, '', '/invite');
  return token;
}

/** Opening a link changes nothing; only the button signs this browser in. */
export function InviteView(props: { token: string; signedIn: boolean }) {
  const send = async (confirm: boolean) =>
    (await apiPost('/auth/invite', { token: props.token, confirm }) as { data: { name: string } }).data;
  const [invited, { refetch }] = createResource(() => send(false));
  const refused = () => invited.error instanceof ApiError && invited.error.status === 404;
  const signIn = createAction();
  const confirm = () => void signIn.run(async () => {
    await send(true);
    window.location.assign('/');
  });

  return (
    <main class="auth-stage"><section class="auth-panel">
      <img src="/favicon.svg" alt="" />
      <Show when={!invited.loading} fallback={<Loading text="Checking your link…" />}>
        <Show when={!invited.error && invited()} fallback={<>
          <Show when={refused()} fallback={<>
            <h1>Your link could not be checked</h1>
            <p role="alert">Sorrel Hub did not answer as expected. The link was not used up.</p>
            <button type="button" onClick={() => void refetch()}>Try again</button>
          </>}>
            <h1>This link does not work</h1>
            <p role="alert">It is invalid, expired or already used. Ask your Hub operator for a new one.</p>
          </Show>
          <Show when={props.signedIn}><a class="button primary" href="/">Continue to the Hub</a></Show>
        </>}>
          {(person) => <>
            <h1>Sign in as {person().name}?</h1>
            <p>Continue only if this is you and the link came from your Hub operator. It signs in this browser and then stops working.</p>
            <Show when={props.signedIn}><p>You are already signed in here. Signing in ends that session.</p></Show>
            <button type="button" disabled={signIn.pending()} onClick={confirm}>{signIn.pending() ? 'Signing in…' : 'Sign in'}</button>
            <Show when={signIn.error()}><p class="error" role="alert">{signIn.error()}</p></Show>
          </>}
        </Show>
      </Show>
    </section></main>
  );
}
