import { act, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { HEALTH_POLL_MS } from '../health/useHealthConsole';
import { HealthPage } from '../pages/HealthPage';
import { installHealthFake, seedHealthView } from './healthFake';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Health page', () => {
  it('renders seeded latency, usage, breaker, watchdog and retention views', async () => {
    const user = userEvent.setup();
    installHealthFake();
    render(<HealthPage />);
    expect(await screen.findByRole('heading', { name: 'System health' })).toBeInTheDocument();
    expect(await screen.findByRole('heading', { name: 'Watchdog' })).toBeInTheDocument();
    expect(screen.getByText('Pass-through')).toBeInTheDocument();
    expect(screen.getByText('3500 ms')).toBeInTheDocument();
    expect(screen.getByText('100 / 100')).toBeInTheDocument();
    expect(screen.getByRole('list', { name: 'Watchdog events' })).toHaveTextContent(
      'Pass-through entered · p95 3500 ms (budget 3000 ms) · 2 min 10 s after start',
    );
    expect(screen.getByText('Last run 2026-12-26T03:00:00Z')).toBeInTheDocument();
    expect(screen.getByText('Transcripts deleted').nextElementSibling).toHaveTextContent('12');

    // Latency chart: native progress bars plus numeric table toggle.
    expect(screen.getByLabelText('brain p50 latency')).toHaveValue(120);
    expect(screen.getByLabelText('brain p95 latency')).toHaveValue(450);
    expect(screen.getByText('p95 700 ms')).toBeInTheDocument();
    const latencyGroup = screen.getByRole('group', { name: 'Latency visualization style' });
    expect(within(latencyGroup).getByRole('button', { name: 'Bars' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(latencyGroup).getByRole('button', { name: 'Table' }));
    const latencyTable = screen.getByRole('table', { name: 'Latency percentiles' });
    const brainRow = within(latencyTable).getByText('brain').closest('tr');
    expect(brainRow?.textContent).toContain('120 ms');
    expect(brainRow?.textContent).toContain('450 ms');
    expect(brainRow?.textContent).toContain('20');
    await user.click(within(latencyGroup).getByRole('button', { name: 'Bars' }));
    expect(screen.queryByRole('table', { name: 'Latency percentiles' })).toBeNull();

    // Usage chart: cost/day bars plus numeric table toggle.
    expect(screen.getByLabelText('2026-12-26 cost in USD')).toHaveValue(0.75);
    expect(screen.getByText('$0.75 · 4 metered events')).toBeInTheDocument();
    const usageGroup = screen.getByRole('group', { name: 'Usage visualization style' });
    await user.click(within(usageGroup).getByRole('button', { name: 'Table' }));
    const usageTable = screen.getByRole('table', { name: 'Daily usage cost' });
    expect(within(usageTable).getAllByRole('row')).toHaveLength(4);
    expect(within(usageTable).getByText('$2.25')).toBeInTheDocument();

    // Breaker status table + event log.
    const breakerTable = screen.getByRole('table', { name: 'Circuit breaker status' });
    const breakerRow = within(breakerTable).getByText('openrouter').closest('tr');
    expect(breakerRow?.textContent).toContain('Open');
    expect(breakerRow?.textContent).toContain('12 s');
    expect(screen.getByRole('list', { name: 'Breaker events' })).toHaveTextContent(
      'openrouter · Opened · 45s ago',
    );
  });

  it('refreshes on the polling interval when the event snapshot changes', async () => {
    vi.useFakeTimers();
    const fake = installHealthFake();
    render(<HealthPage />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText('$0.75 · 4 metered events')).toBeInTheDocument();
    expect(fake.requests).toHaveLength(1);

    const base = seedHealthView();
    const watchdog = base.watchdog;
    if (watchdog === null) throw new Error('seed watchdog missing');
    fake.view = {
      ...base,
      generated_at: '2026-12-26T10:00:05Z',
      watchdog: { ...watchdog, state: 'normal', p95_ms: 1800 },
      usage: {
        window_days: 14,
        days: [{ day: '2026-12-26', cost_usd: 0.99, events: 7 }],
      },
      breakers: {
        ...base.breakers,
        events: [
          {
            provider_id: '22222222-2222-4222-8222-222222222222',
            provider: 'openrouter',
            kind: 'closed',
            age_ms: 1000,
          },
          ...base.breakers.events,
        ],
      },
    };
    await act(async () => {
      await vi.advanceTimersByTimeAsync(HEALTH_POLL_MS);
    });
    expect(screen.getByText('$0.99 · 7 metered events')).toBeInTheDocument();
    expect(screen.getByText('Normal')).toBeInTheDocument();
    expect(screen.getByText(/last updated 2026-12-26T10:00:05Z/)).toBeInTheDocument();
    expect(screen.getByRole('list', { name: 'Breaker events' })).toHaveTextContent(
      'openrouter · Closed · 1s ago',
    );
    expect(fake.requests).toHaveLength(2);
  });

  it('supports manual refresh', async () => {
    const user = userEvent.setup();
    const fake = installHealthFake();
    render(<HealthPage />);
    expect(await screen.findByRole('heading', { name: 'Latency p50/p95' })).toBeInTheDocument();
    fake.view = { ...seedHealthView(), generated_at: '2026-12-26T10:00:10Z' };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByText(/last updated 2026-12-26T10:00:10Z/)).toBeInTheDocument();
    expect(fake.requests).toHaveLength(2);
  });

  it('shows an error when the initial load fails', async () => {
    installHealthFake({ failGet: true });
    render(<HealthPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('database unavailable');
    expect(screen.queryByRole('heading', { name: 'Latency p50/p95' })).toBeNull();
  });
});
