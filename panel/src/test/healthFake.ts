import { vi } from 'vitest';
import type { HealthView } from '../healthApi';

export interface HealthFake {
  requests: string[];
  view: HealthView;
}

export interface HealthFakeOptions {
  failGet?: boolean;
  view?: HealthView;
}

export function seedHealthView(): HealthView {
  return {
    status: 'ok',
    generated_at: '2026-12-26T10:00:00Z',
    retention: {
      last_run_at: '2026-12-26T03:00:00Z',
      calls_deleted: 4,
      transcripts_deleted: 12,
      history_deleted: 3,
      outbox_deleted: 8,
    },
    watchdog: {
      state: 'pass_through',
      p95_ms: 3500,
      samples: 100,
      budget_ms: 3000,
      window: 100,
      sustain_ms: 120000,
      events: [
        {
          kind: 'pass_through_entered',
          p95_ms: 3500,
          budget_ms: 3000,
          at_ms: 130000,
        },
      ],
    },
    latency: {
      window_hours: 24,
      stages: [
        { stage: 'brain', p50_ms: 120, p95_ms: 450, samples: 20 },
        { stage: 'summary', p50_ms: 300, p95_ms: 700, samples: 5 },
      ],
    },
    breakers: {
      statuses: [
        {
          provider_id: '22222222-2222-4222-8222-222222222222',
          provider: 'openrouter',
          state: 'open',
          consecutive_failures: 3,
          probe_in_flight: false,
          retry_in_ms: 12000,
        },
      ],
      events: [
        {
          provider_id: '22222222-2222-4222-8222-222222222222',
          provider: 'openrouter',
          kind: 'opened',
          age_ms: 45000,
        },
      ],
    },
    usage: {
      window_days: 14,
      days: [
        { day: '2026-12-24', cost_usd: 1.5, events: 10 },
        { day: '2026-12-25', cost_usd: 2.25, events: 15 },
        { day: '2026-12-26', cost_usd: 0.75, events: 4 },
      ],
    },
  };
}

function jsonResponse(body: unknown, status: number): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

export function installHealthFake(options: HealthFakeOptions = {}): HealthFake {
  const fake: HealthFake = {
    requests: [],
    view: options.view ?? seedHealthView(),
  };
  const fetchMock = vi.fn(
    async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const method = init?.method ?? 'GET';
      if (url === '/health' && method === 'GET') {
        fake.requests.push(url);
        if (options.failGet === true) {
          return jsonResponse({ error: 'database unavailable' }, 500);
        }
        return jsonResponse(fake.view, 200);
      }
      return new Response('not found', { status: 404 });
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return fake;
}
