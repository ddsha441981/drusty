import type { BudgetView } from '../../budgetsApi';

export interface ScopeRow {
  scope: string;
  dailySpent: number;
  monthlySpent: number;
  dailyCap: number | null;
  monthlyCap: number | null;
}

export function scopeLabel(scope: string): string {
  return scope === 'tenant' ? 'All tasks (tenant)' : scope;
}

export function formatUsd(value: number): string {
  return `$${value.toFixed(2)}`;
}

export function buildScopeRows(view: BudgetView): ScopeRow[] {
  const rows: ScopeRow[] = [
    {
      scope: 'tenant',
      dailySpent: view.spend.daily_spent_usd,
      monthlySpent: view.spend.monthly_spent_usd,
      dailyCap: view.config.tenant_caps.daily_usd,
      monthlyCap: view.config.tenant_caps.monthly_usd,
    },
  ];
  for (const task of view.tasks) {
    const spend = view.spend.tasks.find((entry) => entry.task === task);
    const caps = view.config.task_caps[task];
    rows.push({
      scope: task,
      dailySpent: spend?.daily_spent_usd ?? 0,
      monthlySpent: spend?.monthly_spent_usd ?? 0,
      dailyCap: caps?.daily_usd ?? null,
      monthlyCap: caps?.monthly_usd ?? null,
    });
  }
  // Spend-only tasks (for example voice_room, which is not cap-able) still
  // appear on the budget page with no caps.
  for (const spend of view.spend.tasks) {
    if (spend.task === 'tenant' || view.tasks.includes(spend.task)) continue;
    rows.push({
      scope: spend.task,
      dailySpent: spend.daily_spent_usd,
      monthlySpent: spend.monthly_spent_usd,
      dailyCap: null,
      monthlyCap: null,
    });
  }
  return rows;
}
