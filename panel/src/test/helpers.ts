import { vi } from 'vitest';
import type { LiveCall } from '../live/protocol';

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
      if (url === '/providers' && method === 'GET') {
        return json({ providers: [] }, 200);
      }
      if (url === '/keys/health' && method === 'GET') {
        return json({ keys: [] }, 200);
      }
      if (url === '/routes' && method === 'GET') {
        return json({ routes: [] }, 200);
      }
      if ((url === '/calls' || url.startsWith('/calls?')) && method === 'GET') {
        return json({ calls: [], total: 0, limit: 20, offset: 0 }, 200);
      }
      if (url === '/budgets' && method === 'GET') {
        return json(
          {
            config: {
              alert_threshold: 0.8,
              breach_action: 'degrade_ladder',
              tenant_caps: { daily_usd: null, monthly_usd: null },
              task_caps: {},
            },
            spend: {
              day: '2026-12-24',
              month: '2026-12',
              daily_spent_usd: 0,
              monthly_spent_usd: 0,
              tasks: [],
            },
            tasks: ['brain', 'classify', 'summary', 'embed'],
          },
          200,
        );
      }
      if (url === '/modes' && method === 'GET') {
        return json({ modes: [] }, 200);
      }
      if (url === '/feedback/stats' && method === 'GET') {
        return json({ modes: [], monthly: [] }, 200);
      }
      if (url === '/health' && method === 'GET') {
        return json(
          {
            status: 'ok',
            generated_at: '2026-12-26T10:00:00Z',
            retention: null,
            watchdog: null,
            latency: { window_hours: 24, stages: [] },
            breakers: { statuses: [], events: [] },
            usage: {
              window_days: 14,
              days: [{ day: '2026-12-26', cost_usd: 0, events: 0 }],
            },
          },
          200,
        );
      }
      return new Response('not found', { status: 404 });
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return server;
}

export const LIVE_CALL_ID = '11111111-1111-4111-8111-111111111111';

export function sampleLiveCall(overrides: Partial<LiveCall> = {}): LiveCall {
  return {
    call_id: LIVE_CALL_ID,
    call_sid: 'CA-T061',
    alias: 'CALLER-4',
    label: 'Family',
    masked: '98xxxx3210',
    mode: 'normal',
    state: 'greeting',
    started_at: '2026-12-23T10:00:00Z',
    transcript: [],
    total_cost_usd: 0,
    ...overrides,
  };
}

export class FakeSocket {
  static instances: FakeSocket[] = [];
  readonly url: string;
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  closeCalls = 0;

  constructor(url: string) {
    this.url = url;
    FakeSocket.instances.push(this);
  }

  send(): void {
    // The live WS contract is server-push only.
  }

  close(): void {
    this.closeCalls += 1;
    this.onclose?.();
  }

  open(): void {
    this.onopen?.();
  }

  emit(payload: unknown): void {
    const data = typeof payload === 'string' ? payload : JSON.stringify(payload);
    this.onmessage?.({ data });
  }

  serverClose(): void {
    this.onclose?.();
  }
}

export function installWebSocket(): void {
  FakeSocket.instances = [];
  vi.stubGlobal('WebSocket', FakeSocket);
}

export function latestSocket(): FakeSocket {
  const socket = FakeSocket.instances.at(-1);
  if (socket === undefined) {
    throw new Error('no WebSocket instance created');
  }
  return socket;
}
