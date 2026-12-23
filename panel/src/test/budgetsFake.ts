import { vi } from 'vitest';
import type { BudgetView } from '../budgetsApi';

export interface WireRequest {
  method: string;
  url: string;
  body: string | null;
}

export interface BudgetsFake {
  requests: WireRequest[];
  view: BudgetView;
  failNextPut: string | null;
}

export interface BudgetsFakeOptions {
  view?: BudgetView;
  failGet?: boolean;
}

type Json = Record<string, unknown>;

function asObject(value: unknown): Json | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Json)
    : null;
}

export function seedBudgetView(): BudgetView {
  return {
    config: {
      alert_threshold: 0.8,
      breach_action: 'degrade_ladder',
      tenant_caps: { daily_usd: 5, monthly_usd: null },
      task_caps: { brain: { daily_usd: 2, monthly_usd: 30 } },
    },
    spend: {
      day: '2026-12-24',
      month: '2026-12',
      daily_spent_usd: 1.75,
      monthly_spent_usd: 12.5,
      tasks: [
        { task: 'brain', daily_spent_usd: 1.5, monthly_spent_usd: 10 },
        { task: 'summary', daily_spent_usd: 0.25, monthly_spent_usd: 2.5 },
      ],
    },
    tasks: ['brain', 'classify', 'summary', 'embed'],
  };
}

function jsonResponse(body: unknown, status: number): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

const TASK_SLUGS = ['brain', 'classify', 'summary', 'embed'];
const ACTIONS = ['degrade_ladder', 'message_only', 'alert_only'];

function numOrNull(value: unknown): number | null | undefined {
  if (value === null || value === undefined) return null;
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined;
}

function parseCaps(
  value: unknown,
): { daily_usd: number | null; monthly_usd: number | null } | null {
  if (value === undefined) return { daily_usd: null, monthly_usd: null };
  const obj = asObject(value);
  if (obj === null) return null;
  const daily = numOrNull(obj.daily_usd);
  const monthly = numOrNull(obj.monthly_usd);
  if (daily === undefined || monthly === undefined) return null;
  return { daily_usd: daily, monthly_usd: monthly };
}

function validatePut(body: Json): string | null {
  const threshold = body.alert_threshold;
  if (
    typeof threshold !== 'number' ||
    !Number.isFinite(threshold) ||
    threshold <= 0 ||
    threshold >= 1
  ) {
    return 'alert threshold must be between 0 and 1 (exclusive)';
  }
  if (typeof body.breach_action !== 'string' || !ACTIONS.includes(body.breach_action)) {
    return 'breach action must be degrade_ladder, message_only or alert_only';
  }
  const tenant = parseCaps(body.tenant_caps);
  if (tenant === null) return 'invalid request body';
  for (const amount of [tenant.daily_usd, tenant.monthly_usd]) {
    if (amount !== null && amount <= 0) return 'cap for tenant must be a positive amount';
  }
  const rawTasks = body.task_caps ?? {};
  const tasks = asObject(rawTasks);
  if (tasks === null) return 'invalid request body';
  for (const [task, raw] of Object.entries(tasks)) {
    if (!TASK_SLUGS.includes(task)) return `unknown cap task: ${task}`;
    const caps = parseCaps(raw);
    if (caps === null) return 'invalid request body';
    for (const amount of [caps.daily_usd, caps.monthly_usd]) {
      if (amount !== null && amount <= 0) return `cap for ${task} must be a positive amount`;
    }
  }
  return null;
}

export function installBudgetsFake(options: BudgetsFakeOptions = {}): BudgetsFake {
  const fake: BudgetsFake = {
    requests: [],
    view: options.view ?? seedBudgetView(),
    failNextPut: null,
  };
  const fetchMock = vi.fn(
    async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const method = init?.method ?? 'GET';
      const body = typeof init?.body === 'string' ? init.body : null;
      fake.requests.push({ method, url, body });
      if (url === '/budgets' && method === 'GET') {
        if (options.failGet === true) {
          return jsonResponse({ error: 'database unavailable' }, 500);
        }
        return jsonResponse(fake.view, 200);
      }
      if (url === '/budgets' && method === 'PUT') {
        if (fake.failNextPut !== null) {
          const message = fake.failNextPut;
          fake.failNextPut = null;
          return jsonResponse({ error: message }, 400);
        }
        const parsed = asObject(body === null ? null : JSON.parse(body));
        if (parsed === null) return jsonResponse({ error: 'invalid request body' }, 400);
        const error = validatePut(parsed);
        if (error !== null) return jsonResponse({ error }, 400);
        const tenant = parseCaps(parsed.tenant_caps);
        const rawTasks = asObject(parsed.task_caps ?? {}) ?? {};
        const taskCaps: BudgetView['config']['task_caps'] = {};
        for (const [task, raw] of Object.entries(rawTasks)) {
          const caps = parseCaps(raw);
          if (caps !== null) taskCaps[task] = caps;
        }
        if (tenant !== null) {
          fake.view = {
            ...fake.view,
            config: {
              alert_threshold: parsed.alert_threshold as number,
              breach_action: parsed.breach_action as BudgetView['config']['breach_action'],
              tenant_caps: tenant,
              task_caps: taskCaps,
            },
          };
        }
        return jsonResponse(fake.view, 200);
      }
      return new Response('not found', { status: 404 });
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return fake;
}
