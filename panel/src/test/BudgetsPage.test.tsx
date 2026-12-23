import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BudgetsPage } from '../pages/BudgetsPage';
import { installBudgetsFake } from './budgetsFake';
import type { BudgetsFake } from './budgetsFake';

afterEach(() => {
  vi.unstubAllGlobals();
});

function putRequests(fake: BudgetsFake): Record<string, unknown>[] {
  return fake.requests
    .filter((request) => request.method === 'PUT')
    .map((request) => JSON.parse(request.body ?? '{}') as Record<string, unknown>);
}

async function replaceValue(
  user: ReturnType<typeof userEvent.setup>,
  label: string,
  value: string,
): Promise<void> {
  const input = screen.getByLabelText(label);
  await user.clear(input);
  if (value !== '') {
    await user.type(input, value);
  }
}

describe('Budgets page', () => {
  it('shows spend bars versus caps and toggles to an accessible table', async () => {
    const user = userEvent.setup();
    installBudgetsFake();
    render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });
    expect(screen.getByText('UTC day 2026-12-24 · month 2026-12')).toBeInTheDocument();
    expect(screen.getByText('Daily: $1.75 of $5.00 (35%)')).toBeInTheDocument();
    expect(screen.getByText('Daily: $1.50 of $2.00 (75%)')).toBeInTheDocument();
    expect(screen.getByText('Monthly: $10.00 of $30.00 (33%)')).toBeInTheDocument();
    expect(screen.getByText('Daily: $0.25 spent · no cap')).toBeInTheDocument();
    expect(screen.getByLabelText('All tasks (tenant) Daily spend versus cap')).toHaveValue(35);
    expect(screen.getByLabelText('brain Daily spend versus cap')).toHaveValue(75);
    expect(screen.getByRole('button', { name: 'Bars' })).toHaveAttribute('aria-pressed', 'true');

    await user.click(screen.getByRole('button', { name: 'Table' }));
    const table = screen.getByRole('table', { name: 'Spend versus caps' });
    const rows = within(table).getAllByRole('row');
    expect(rows).toHaveLength(6);
    expect(within(table).getByText('All tasks (tenant)')).toBeInTheDocument();
    const brainRow = within(table).getByText('brain').closest('tr');
    expect(brainRow?.textContent).toContain('$1.50');
    expect(brainRow?.textContent).toContain('$2.00');
    expect(brainRow?.textContent).toContain('$10.00');
    expect(brainRow?.textContent).toContain('$30.00');
    expect(within(table).getAllByText('No cap').length).toBeGreaterThan(0);
    expect(screen.getByRole('button', { name: 'Table' })).toHaveAttribute('aria-pressed', 'true');

    await user.click(screen.getByRole('button', { name: 'Bars' }));
    expect(screen.queryByRole('table', { name: 'Spend versus caps' })).toBeNull();
  });

  it('saves edited caps, threshold and rule and shows the updated view', async () => {
    const user = userEvent.setup();
    const fake = installBudgetsFake();
    render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });

    await replaceValue(user, 'Tenant daily cap (USD)', '7.5');
    await replaceValue(user, 'brain monthly cap (USD)', '25');
    await replaceValue(user, 'Alert threshold (%)', '75');
    await user.selectOptions(screen.getByLabelText('Auto-degrade rule'), 'message_only');
    await user.click(screen.getByRole('button', { name: 'Save budget' }));

    await vi.waitFor(() => {
      expect(putRequests(fake)).toHaveLength(1);
    });
    expect(putRequests(fake)[0]).toEqual({
      alert_threshold: 0.75,
      breach_action: 'message_only',
      tenant_caps: { daily_usd: 7.5, monthly_usd: null },
      task_caps: { brain: { daily_usd: 2, monthly_usd: 25 } },
    });
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Budget config saved. Rule changes apply to the next completion.',
    );
    expect(screen.getByText('Daily: $1.75 of $7.50 (23%)')).toBeInTheDocument();
    expect(screen.getByText('Monthly: $10.00 of $25.00 (40%)')).toBeInTheDocument();
  });

  it('clears caps to null and drops tasks with no caps from the payload', async () => {
    const user = userEvent.setup();
    const fake = installBudgetsFake();
    render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });

    await replaceValue(user, 'Tenant daily cap (USD)', '');
    await replaceValue(user, 'brain daily cap (USD)', '');
    await replaceValue(user, 'brain monthly cap (USD)', '');
    await user.click(screen.getByRole('button', { name: 'Save budget' }));

    await vi.waitFor(() => {
      expect(putRequests(fake)).toHaveLength(1);
    });
    expect(putRequests(fake)[0]).toEqual({
      alert_threshold: 0.8,
      breach_action: 'degrade_ladder',
      tenant_caps: { daily_usd: null, monthly_usd: null },
      task_caps: {},
    });
  });

  it('rejects zero, negative caps and out-of-range thresholds without a PUT', async () => {
    const user = userEvent.setup();
    const fake = installBudgetsFake();
    render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });

    await replaceValue(user, 'Tenant daily cap (USD)', '0');
    await replaceValue(user, 'brain daily cap (USD)', '-3');
    await replaceValue(user, 'Alert threshold (%)', '100');
    await user.click(screen.getByRole('button', { name: 'Save budget' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Please fix the highlighted fields.',
    );
    expect(screen.getAllByText('Enter a positive USD amount or leave blank.')).toHaveLength(2);
    expect(
      screen.getByText('Enter a percentage between 0 and 100 (exclusive).'),
    ).toBeInTheDocument();
    const tenantDaily = screen.getByLabelText('Tenant daily cap (USD)');
    expect(tenantDaily).toHaveAttribute('aria-invalid', 'true');
    expect(tenantDaily).toHaveAttribute('aria-describedby', 'tenant-daily-error');
    const threshold = screen.getByLabelText('Alert threshold (%)');
    expect(threshold).toHaveAttribute('aria-describedby', 'threshold-error');
    expect(putRequests(fake)).toHaveLength(0);
  });

  it('surfaces server save errors and keeps the previous view', async () => {
    const user = userEvent.setup();
    const fake = installBudgetsFake();
    render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });
    fake.failNextPut = 'database unavailable';
    await user.click(screen.getByRole('button', { name: 'Save budget' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('database unavailable');
    expect(screen.queryByRole('status')).toBeNull();
    expect(screen.getByText('Daily: $1.75 of $5.00 (35%)')).toBeInTheDocument();
  });

  it('shows an error when the initial load fails', async () => {
    installBudgetsFake({ failGet: true });
    render(<BudgetsPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('database unavailable');
    expect(screen.queryByRole('heading', { name: 'Current spend vs caps' })).toBeNull();
  });
});
