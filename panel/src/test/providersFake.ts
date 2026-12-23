import { vi } from 'vitest';

export interface WireRequest {
  method: string;
  url: string;
  body: string | null;
}

export interface FakeKey {
  id: string;
  provider_id: string;
  label: string;
  masked: string;
  enabled: boolean;
  requests: number;
  errors: number;
  cooldown_until: string | null;
}

export interface FakeProvider {
  id: string;
  name: string;
  base_url: string;
  kind: string;
  priority: number;
  weight: number;
  enabled: boolean;
  status: string;
  keys: FakeKey[];
}

export interface FakeRoute {
  id: string;
  task: string;
  level: number;
  provider_id: string;
  model: string;
}

export interface PingReply {
  ok: boolean;
  http_status: number | null;
  latency_ms: number;
  detail: string;
}

export interface ProvidersFake {
  requests: WireRequest[];
  responses: string[];
  providers: FakeProvider[];
  routes: FakeRoute[];
  pingResponse: PingReply;
}

function maskSecret(secret: string): string {
  return secret.length <= 4 ? '****' : `****${secret.slice(-4)}`;
}

type Json = Record<string, unknown>;

function asObject(value: unknown): Json {
  return typeof value === 'object' && value !== null ? (value as Json) : {};
}

function str(value: unknown, fallback = ''): string {
  return typeof value === 'string' ? value : fallback;
}

function num(value: unknown, fallback = 0): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

export function installProvidersFake(
  overrides: Partial<Pick<ProvidersFake, 'providers' | 'routes' | 'pingResponse'>> = {},
): ProvidersFake {
  let nextId = 100;
  const fake: ProvidersFake = {
    requests: [],
    responses: [],
    providers: overrides.providers ?? [
      {
        id: 'p-1',
        name: 'openrouter',
        base_url: 'https://openrouter.ai/api/v1',
        kind: 'openai-compatible',
        priority: 10,
        weight: 1,
        enabled: true,
        status: 'unknown',
        keys: [
          {
            id: 'k-1',
            provider_id: 'p-1',
            label: 'primary',
            masked: '****1234',
            enabled: true,
            requests: 3,
            errors: 1,
            cooldown_until: '2026-12-23T12:05:00Z',
          },
        ],
      },
      {
        id: 'p-2',
        name: 'ollama',
        base_url: 'http://127.0.0.1:11434/v1',
        kind: 'openai-compatible',
        priority: 100,
        weight: 1,
        enabled: true,
        status: 'unknown',
        keys: [],
      },
    ],
    routes: overrides.routes ?? [
      { id: 'r-1', task: 'brain', level: 1, provider_id: 'p-1', model: 'openrouter-model' },
      { id: 'r-2', task: 'brain', level: 2, provider_id: 'p-2', model: 'llama-local' },
      { id: 'r-3', task: 'summary', level: 1, provider_id: 'p-1', model: 'summary-model' },
    ],
    pingResponse: overrides.pingResponse ?? {
      ok: true,
      http_status: 200,
      latency_ms: 42,
      detail: 'models probe ok',
    },
  };

  const providerView = (provider: FakeProvider): Json => ({
    id: provider.id,
    name: provider.name,
    base_url: provider.base_url,
    kind: provider.kind,
    priority: provider.priority,
    weight: provider.weight,
    enabled: provider.enabled,
    status: provider.status,
    keys: provider.keys.map((key) => ({
      id: key.id,
      tenant_id: 'tenant-1',
      provider_id: key.provider_id,
      label: key.label,
      masked: key.masked,
      enabled: key.enabled,
    })),
  });

  const routeViews = (): Json[] => {
    const rows = fake.routes.map((route) => {
      const provider = fake.providers.find((item) => item.id === route.provider_id);
      return {
        id: route.id,
        task: route.task,
        level: route.level,
        provider_id: route.provider_id,
        provider_name: provider?.name ?? 'unknown',
        model: route.model,
        priority: provider?.priority ?? 100,
        weight: provider?.weight ?? 1,
        provider_enabled: provider?.enabled ?? false,
      };
    });
    rows.sort(
      (a, b) =>
        a.task.localeCompare(b.task) ||
        a.priority - b.priority ||
        b.weight - a.weight ||
        a.level - b.level ||
        a.provider_id.localeCompare(b.provider_id) ||
        a.id.localeCompare(b.id),
    );
    return rows as unknown as Json[];
  };

  const keyHealth = (): Json[] =>
    fake.providers.flatMap((provider) =>
      provider.keys.map((key) => ({
        id: key.id,
        tenant_id: 'tenant-1',
        provider_id: key.provider_id,
        label: key.label,
        masked: key.masked,
        enabled: key.enabled,
        requests: key.requests,
        errors: key.errors,
        cooldown_until: key.cooldown_until,
      })),
    );

  const findProvider = (id: string): FakeProvider | undefined =>
    fake.providers.find((provider) => provider.id === id);

  const json = (body: Json | Json[], status = 200): Response => {
    const text = JSON.stringify(body);
    fake.responses.push(text);
    return new Response(text, { status, headers: { 'Content-Type': 'application/json' } });
  };

  const handle = (method: string, url: string, body: unknown): Response => {
    const parsed = asObject(body);
    if (url === '/providers' && method === 'GET') {
      return json({ providers: fake.providers.map(providerView) });
    }
    if (url === '/providers' && method === 'POST') {
      const id = `p-${nextId}`;
      nextId += 1;
      const secret = str(parsed.secret);
      const provider: FakeProvider = {
        id,
        name: str(parsed.name),
        base_url: str(parsed.base_url),
        kind: str(parsed.kind, 'openai-compatible'),
        priority: num(parsed.priority, 100),
        weight: num(parsed.weight, 1),
        enabled: true,
        status: 'unknown',
        keys:
          secret === ''
            ? []
            : [
                {
                  id: `k-${nextId}`,
                  provider_id: id,
                  label: str(parsed.label, 'primary'),
                  masked: maskSecret(secret),
                  enabled: true,
                  requests: 0,
                  errors: 0,
                  cooldown_until: null,
                },
              ],
      };
      nextId += 1;
      fake.providers.push(provider);
      return json(providerView(provider), 201);
    }
    const providerMatch = /^\/providers\/([^/]+)(?:\/(rotate|disable|ping))?$/.exec(url);
    if (providerMatch !== null && method !== 'GET') {
      const id = decodeURIComponent(providerMatch[1] ?? '');
      const action = providerMatch[2];
      const provider = findProvider(id);
      if (provider === undefined) return json({ error: 'provider not found' }, 404);
      if (action === undefined && method === 'PUT') {
        if (typeof parsed.name === 'string') provider.name = parsed.name;
        if (typeof parsed.base_url === 'string') provider.base_url = parsed.base_url;
        if (typeof parsed.kind === 'string') provider.kind = parsed.kind;
        if (typeof parsed.priority === 'number') provider.priority = parsed.priority;
        if (typeof parsed.weight === 'number') provider.weight = parsed.weight;
        if (typeof parsed.enabled === 'boolean') provider.enabled = parsed.enabled;
        return json(providerView(provider));
      }
      if (action === 'rotate' && method === 'POST') {
        const secret = str(parsed.secret);
        for (const key of provider.keys) key.enabled = false;
        const created: FakeKey = {
          id: `k-${nextId}`,
          provider_id: provider.id,
          label: str(parsed.label, 'primary'),
          masked: maskSecret(secret),
          enabled: true,
          requests: 0,
          errors: 0,
          cooldown_until: null,
        };
        nextId += 1;
        provider.keys.push(created);
        return json(
          {
            id: created.id,
            tenant_id: 'tenant-1',
            provider_id: created.provider_id,
            label: created.label,
            masked: created.masked,
            enabled: created.enabled,
          },
          201,
        );
      }
      if (action === 'disable' && method === 'POST') {
        provider.enabled = false;
        return json(providerView(provider));
      }
      if (action === 'ping' && method === 'POST') {
        const ping = fake.pingResponse;
        provider.status = ping.ok ? 'healthy' : 'unhealthy';
        return json({
          ok: ping.ok,
          http_status: ping.http_status,
          latency_ms: ping.latency_ms,
          detail: ping.detail,
        });
      }
    }
    if (url === '/keys/health' && method === 'GET') {
      return json({ keys: keyHealth() });
    }
    if (url === '/routes' && method === 'GET') {
      return json({ routes: routeViews() });
    }
    const reorderMatch = /^\/routes\/([^/]+)\/order$/.exec(url);
    if (reorderMatch !== null && method === 'PUT') {
      const task = reorderMatch[1] ?? '';
      const routeIds = Array.isArray(parsed.route_ids)
        ? parsed.route_ids.filter((id): id is string => typeof id === 'string')
        : [];
      const taskRoutes = fake.routes.filter((route) => route.task === task);
      const exists =
        routeIds.length === taskRoutes.length &&
        routeIds.every((id) => taskRoutes.some((route) => route.id === id));
      if (!exists) return json({ error: "route_ids must match the task's routes" }, 400);
      const providerRank: string[] = [];
      routeIds.forEach((routeId, index) => {
        const route = taskRoutes.find((item) => item.id === routeId);
        if (route !== undefined) {
          route.level = index + 1;
          if (!providerRank.includes(route.provider_id)) providerRank.push(route.provider_id);
        }
      });
      providerRank.forEach((providerId, index) => {
        const provider = findProvider(providerId);
        if (provider !== undefined) provider.priority = index + 1;
      });
      return json({ routes: routeViews() });
    }
    return new Response('not found', { status: 404 });
  };

  const fetchMock = vi.fn(
    async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const method = (init?.method ?? 'GET').toUpperCase();
      const rawBody = typeof init?.body === 'string' ? init.body : null;
      fake.requests.push({ method, url, body: rawBody });
      let body: unknown = null;
      if (rawBody !== null) {
        try {
          body = JSON.parse(rawBody);
        } catch {
          body = {};
        }
      }
      return handle(method, url, body);
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return fake;
}
