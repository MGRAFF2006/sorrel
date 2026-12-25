import { createSignal } from 'solid-js';

export type Principal = { type: string; id: string };

export const LOCAL_PRINCIPAL: Principal = { type: 'user', id: 'local' };

export type HubCapabilities = {
  modules: {
    core: boolean;
    actions: boolean;
    agents: boolean;
    secrets: boolean;
    objectStorage: 'fs' | 'memory';
  };
  auth: {
    mode: 'dev' | 'workos' | 'oidc' | 'invite';
    /** Present when sessions are established (never WorkOS on hot path). */
    session?: 'cookie' | 'bearer' | 'none';
    browserLogin?: boolean;
    /** `device` when `sorrel login` can be approved in this browser. */
    cliLogin?: 'device' | 'none';
    /** Lifetime in days of tokens issued by `sorrel login`. */
    cliTokenTtlDays?: number;
  };
  convex: {
    enabled: boolean;
  };
  collaboration?: { proposalTransitions: Record<string, string[]>; integration?: { version: number; available: boolean; limitation?: string | null } };
  deploy: 'saas' | 'selfhost' | 'dev';
};

export type HubSessionInfo = {
  auth: {
    mode: 'dev' | 'workos' | 'oidc' | 'invite';
    session: 'cookie' | 'bearer' | 'none';
    browserLogin?: boolean;
    cliLogin?: 'device' | 'none';
  };
  session: {
    sessionId: string;
    authMode: 'dev' | 'workos' | 'oidc' | 'invite';
    principal: Principal;
    idpSubject: string | null;
    expiresAt: number | null;
  } | null;
};

export type ApiFetch = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

const [apiConnected, setApiConnected] = createSignal<boolean | null>(null);
export const useApiConnection = () => apiConnected;
const [authenticationRequired, setAuthenticationRequired] = createSignal(false);
export const useAuthenticationRequired = () => authenticationRequired;

let apiBase = '/api';
const browserFetch: ApiFetch = (input, init) => globalThis.fetch(input, init);
let apiFetch: ApiFetch = browserFetch;

export type ApiClientOptions = {
  baseUrl?: string;
  fetch?: ApiFetch;
};

/** Configure transport for the active host. Each host mounts one Hub app. */
export function configureApiClient(options: ApiClientOptions = {}) {
  apiBase = (options.baseUrl ?? '/api').replace(/\/$/, '');
  apiFetch = options.fetch ?? browserFetch;
  setAuthenticationRequired(false);
}

/** Optional override for hosts/tests — defaults to session store principal. */
let principalProvider: (() => Principal) | null = null;

export function setPrincipalProvider(provider: (() => Principal) | null) {
  principalProvider = provider;
}

function currentPrincipal(): Principal {
  if (principalProvider) return principalProvider();
  return LOCAL_PRINCIPAL;
}

/** A request the Hub answered with an error. */
export class ApiError extends Error {
  constructor(message: string, readonly status: number) {
    super(message);
  }
}

export async function apiRequest(method: string, path: string, body?: unknown) {
  const headers: Record<string, string> = { accept: 'application/json' };
  const init: RequestInit = { method, headers, credentials: 'same-origin' };
  if (method !== 'GET' && method !== 'HEAD') {
    headers['x-sorrel-acting-principal'] = JSON.stringify(currentPrincipal());
  }
  if (body !== undefined) {
    headers['content-type'] = 'application/json';
    init.body = JSON.stringify(body);
  }
  let response: Response;
  try {
    response = await apiFetch(`${apiBase}${path}`, init);
    setApiConnected(response.status < 500);
    if (response.status === 401) setAuthenticationRequired(true);
  } catch (error) {
    setApiConnected(false);
    throw error;
  }
  const text = await response.text();
  let payload: unknown;
  try {
    payload = text ? JSON.parse(text) : null;
  } catch {
    payload = { raw: text };
  }
  if (!response.ok) {
    const message =
      (payload as { error?: { message?: string } })?.error?.message ??
      `request failed (${response.status})`;
    throw new ApiError(message, response.status);
  }
  if (path === '/session') setAuthenticationRequired(false);
  return payload;
}

/** The same configured transport endpoint is usable by CLI remotes. */
export function getApiBaseUrl(): string {
  return new URL(apiBase, globalThis.location?.href ?? 'http://localhost').href.replace(/\/$/, '');
}

export function apiGet(path: string) {
  return apiRequest('GET', path);
}

export function apiPost(path: string, body: unknown) {
  return apiRequest('POST', path, body);
}

export function apiPatch(path: string, body: unknown) {
  return apiRequest('PATCH', path, body);
}

export function apiDelete(path: string) {
  return apiRequest('DELETE', path);
}

/** Hub list responses use `{ data: [...] }`. */
export function unwrapList(payload: unknown): unknown[] {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  const obj = payload as Record<string, unknown>;
  if (Array.isArray(obj.data)) return obj.data;
  if (Array.isArray(obj.items)) return obj.items;
  if (Array.isArray(obj.projects)) return obj.projects;
  if (Array.isArray(obj.repos)) return obj.repos;
  if (Array.isArray(obj.refs)) return obj.refs;
  return [];
}

export function shortId(value: unknown, length = 12): string {
  if (typeof value !== 'string' || value.length === 0) return '—';
  return value.length > length ? value.slice(0, length) : value;
}

export async function fetchCapabilities(): Promise<HubCapabilities | null> {
  try {
    const payload = (await apiGet('/capabilities')) as { data?: HubCapabilities } & HubCapabilities;
    return payload.data ?? payload;
  } catch {
    return null;
  }
}

export async function fetchSession(): Promise<HubSessionInfo | null> {
  try {
    const payload = (await apiGet('/session')) as { data?: HubSessionInfo };
    return payload.data ?? null;
  } catch {
    return null;
  }
}
