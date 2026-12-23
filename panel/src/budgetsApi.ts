/** Typed client for the budget config + spend endpoints (T-065). Every
 * response is runtime-validated; caps are USD amounts or null (uncapped). */

import { asObject, jsonPost, num, requestJson, str } from './providersApi';
import type { ApiResult } from './providersApi';

export const BREACH_ACTIONS = ['degrade_ladder', 'message_only', 'alert_only'] as const;

export type BreachAction = (typeof BREACH_ACTIONS)[number];

export interface Caps {
  daily_usd: number | null;
  monthly_usd: number | null;
}

export interface BudgetConfigView {
  alert_threshold: number;
  breach_action: BreachAction;
  tenant_caps: Caps;
  task_caps: Record<string, Caps>;
}

export interface TaskSpend {
  task: string;
  daily_spent_usd: number;
  monthly_spent_usd: number;
}

export interface SpendView {
  day: string;
  month: string;
  daily_spent_usd: number;
  monthly_spent_usd: number;
  tasks: TaskSpend[];
}

export interface BudgetView {
  config: BudgetConfigView;
  spend: SpendView;
  tasks: string[];
}

export interface BudgetUpdate {
  alert_threshold: number;
  breach_action: BreachAction;
  tenant_caps: Caps;
  task_caps: Record<string, Caps>;
}

function parseBreach(value: unknown): BreachAction | null {
  if (typeof value !== 'string') return null;
  return (BREACH_ACTIONS as readonly string[]).includes(value) ? (value as BreachAction) : null;
}

function optNum(value: unknown): number | null | undefined {
  if (value === null) return null;
  const parsed = num(value);
  return parsed === null ? undefined : parsed;
}

function parseCaps(value: unknown): Caps | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const daily = optNum(obj.daily_usd);
  const monthly = optNum(obj.monthly_usd);
  if (daily === undefined || monthly === undefined) return null;
  return { daily_usd: daily, monthly_usd: monthly };
}

function parseCapsMap(value: unknown): Record<string, Caps> | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const out: Record<string, Caps> = {};
  for (const [key, raw] of Object.entries(obj)) {
    const caps = parseCaps(raw);
    if (caps === null) return null;
    out[key] = caps;
  }
  return out;
}

function parseConfig(value: unknown): BudgetConfigView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const threshold = num(obj.alert_threshold);
  const breach = parseBreach(obj.breach_action);
  const tenantCaps = parseCaps(obj.tenant_caps);
  const taskCaps = parseCapsMap(obj.task_caps);
  if (threshold === null || breach === null || tenantCaps === null || taskCaps === null) {
    return null;
  }
  return {
    alert_threshold: threshold,
    breach_action: breach,
    tenant_caps: tenantCaps,
    task_caps: taskCaps,
  };
}

function parseTaskSpend(value: unknown): TaskSpend | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const task = str(obj.task);
  const daily = num(obj.daily_spent_usd);
  const monthly = num(obj.monthly_spent_usd);
  if (task === null || daily === null || monthly === null) return null;
  return { task, daily_spent_usd: daily, monthly_spent_usd: monthly };
}

function parseSpend(value: unknown): SpendView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const day = str(obj.day);
  const month = str(obj.month);
  const daily = num(obj.daily_spent_usd);
  const monthly = num(obj.monthly_spent_usd);
  if (day === null || month === null || daily === null || monthly === null) return null;
  if (!Array.isArray(obj.tasks)) return null;
  const tasks: TaskSpend[] = [];
  for (const raw of obj.tasks) {
    const entry = parseTaskSpend(raw);
    if (entry === null) return null;
    tasks.push(entry);
  }
  return { day, month, daily_spent_usd: daily, monthly_spent_usd: monthly, tasks };
}

function parseBudget(value: unknown): BudgetView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const config = parseConfig(obj.config);
  const spend = parseSpend(obj.spend);
  const rawTasks = obj.tasks;
  if (config === null || spend === null || !Array.isArray(rawTasks)) return null;
  const tasks: string[] = [];
  for (const raw of rawTasks) {
    const task = str(raw);
    if (task === null) return null;
    tasks.push(task);
  }
  return { config, spend, tasks };
}

export function getBudgets(): Promise<ApiResult<BudgetView>> {
  return requestJson('/budgets', { method: 'GET' }, parseBudget);
}

export function updateBudgets(update: BudgetUpdate): Promise<ApiResult<BudgetView>> {
  return requestJson('/budgets', jsonPost('PUT', update), parseBudget);
}
