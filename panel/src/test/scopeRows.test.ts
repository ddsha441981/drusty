import { describe, expect, it } from 'vitest';
import { buildScopeRows } from '../components/budgets/scopeRows';
import { seedBudgetView } from './budgetsFake';

describe('buildScopeRows', () => {
  it('includes spend-only tasks such as voice_room with no caps', () => {
    const view = seedBudgetView();
    view.spend.tasks.push({
      task: 'voice_room',
      daily_spent_usd: 0.04,
      monthly_spent_usd: 0.04,
    });
    const rows = buildScopeRows(view);
    expect(rows.map((row) => row.scope)).toEqual([
      'tenant',
      'brain',
      'classify',
      'summary',
      'embed',
      'voice_room',
    ]);
    const voice = rows.find((row) => row.scope === 'voice_room');
    expect(voice).toEqual({
      scope: 'voice_room',
      dailySpent: 0.04,
      monthlySpent: 0.04,
      dailyCap: null,
      monthlyCap: null,
    });
  });
});
