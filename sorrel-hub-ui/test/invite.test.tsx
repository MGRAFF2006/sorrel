import { fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, expect, test, vi } from 'vitest';
import { HubApp } from '../src/App.tsx';
import { configureApiClient } from '../src/api.ts';
import { createWebPlatform } from '../src/platform.ts';

const TOKEN = 'srl_invite_fixture';

function openHub(path: string, options: { signedIn?: boolean; invite?: (confirm: boolean) => Response } = {}) {
  const invites: unknown[] = [];
  const urls: string[] = [];
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    urls.push(url);
    const json = (data: unknown) => new Response(JSON.stringify({ data }));
    if (url === '/api/capabilities') return json({ deploy: 'saas', auth: { mode: 'invite', browserLogin: true, cliLogin: 'device' }, modules: { core: true }, convex: { enabled: false } });
    if (url === '/api/session') return json({ auth: { mode: 'invite' }, session: options.signedIn ? { principal: { type: 'user', id: 'invite:person_fixture' } } : null });
    if (url === '/api/auth/invite') {
      const body = JSON.parse(String(init?.body));
      invites.push(body);
      return options.invite?.(body.confirm) ?? json({ name: 'Alice Example' });
    }
    return json([]);
  }));
  window.history.pushState({}, '', path);
  render(() => <HubApp platform={createWebPlatform()} />);
  return { invites, urls };
}

afterEach(() => { configureApiClient(); vi.unstubAllGlobals(); window.history.pushState({}, '', '/'); });

test('an opened link leaves the address bar and signs in only after a click', async () => {
  const { invites, urls } = openHub(`/invite#${TOKEN}`);
  expect(await screen.findByRole('heading', { name: 'Sign in as Alice Example?' })).toBeInTheDocument();
  expect(window.location.href).not.toContain(TOKEN);
  expect(invites).toEqual([{ token: TOKEN, confirm: false }]);
  expect(urls.join()).not.toContain(TOKEN);
  fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  await waitFor(() => expect(invites.at(-1)).toEqual({ token: TOKEN, confirm: true }));
});

test('a link that does not work says so and offers no sign-in', async () => {
  const { urls } = openHub('/invite#wrong', { invite: () => new Response(JSON.stringify({ error: { message: 'no' } }), { status: 404 }) });
  expect(await screen.findByRole('heading', { name: 'This link does not work' })).toBeInTheDocument();
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
  expect(urls.some(url => url.includes('/projects'))).toBe(false);
});

test('a signed-in browser is told that its session would end', async () => {
  openHub(`/invite#${TOKEN}`, { signedIn: true });
  expect(await screen.findByText(/already signed in here/)).toBeInTheDocument();
});

test('signed-out people are sent to their link, not to an identity provider', async () => {
  openHub('/cli/activate?code=BCDF-GHJK');
  expect(await screen.findByText(/Open your personal invitation link in this browser, then reload this page/)).toBeInTheDocument();
  expect(screen.queryByRole('link', { name: 'Sign in' })).not.toBeInTheDocument();
});

test('another link opened in the same tab replaces the first', async () => {
  const { invites } = openHub(`/invite#${TOKEN}`);
  await screen.findByRole('heading', { name: 'Sign in as Alice Example?' });
  window.location.hash = 'srl_invite_second';
  await waitFor(() => expect(invites).toEqual([{ token: TOKEN, confirm: false }, { token: 'srl_invite_second', confirm: false }]));
  expect(window.location.href).not.toContain('srl_invite');
  fireEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
  await waitFor(() => expect(invites.at(-1)).toEqual({ token: 'srl_invite_second', confirm: true }));
});

test('a Hub that is down is not mistaken for a bad link', async () => {
  let down = true;
  openHub(`/invite#${TOKEN}`, { invite: () => down
    ? new Response(JSON.stringify({ error: { message: 'down' } }), { status: 503 })
    : new Response(JSON.stringify({ data: { name: 'Alice Example' } })) });
  expect(await screen.findByRole('heading', { name: 'Your link could not be checked' })).toBeInTheDocument();
  down = false;
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
  expect(await screen.findByRole('heading', { name: 'Sign in as Alice Example?' })).toBeInTheDocument();
});
