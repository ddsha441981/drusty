import { vi } from 'vitest';

export interface FakeServer {
  authenticated: boolean;
  loginStatus: number;
}

export function installFetch(options: Partial<FakeServer> = {}): FakeServer {
  const server: FakeServer = { authenticated: false, loginStatus: 200, ...options };
  const json = (body: unknown, status: number): Response =>
    new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  const fetchMock = vi.fn(
    async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const method = init?.method ?? 'GET';
      if (url === '/auth/session') {
        return server.authenticated
          ? json({ authenticated: true }, 200)
          : json({ error: 'unauthorized' }, 401);
      }
      if (url === '/auth/login' && method === 'POST') {
        if (server.loginStatus === 200) {
          server.authenticated = true;
          return json({ ok: true }, 200);
        }
        return json({ error: 'rejected' }, server.loginStatus);
      }
      if (url === '/auth/logout' && method === 'POST') {
        server.authenticated = false;
        return new Response(null, { status: 204 });
      }
      return new Response('not found', { status: 404 });
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return server;
}
