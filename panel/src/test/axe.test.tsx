import axe from 'axe-core';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { BudgetsPage } from '../pages/BudgetsPage';
import { CallsPage } from '../pages/CallsPage';
import { HealthPage } from '../pages/HealthPage';
import { ModesPage } from '../pages/ModesPage';
import { ProvidersPage } from '../pages/ProvidersPage';
import { AuthProvider } from '../auth';
import { installFetch, installWebSocket, latestSocket, sampleLiveCall } from './helpers';
import { installBudgetsFake } from './budgetsFake';
import { installCallsFake } from './callsFake';
import { installHealthFake } from './healthFake';
import { installModesFake } from './modesFake';
import { installProvidersFake } from './providersFake';

// jsdom has no layout/paint, so axe's color-contrast rule cannot evaluate;
// contrast is checked manually against the palette in styles.css (>= 4.5:1).
const AXE_OPTIONS: axe.RunOptions = {
  rules: { 'color-contrast': { enabled: false } },
};

async function criticalViolations(container: HTMLElement): Promise<string[]> {
  const results = await axe.run(container, AXE_OPTIONS);
  return results.violations
    .filter((violation) => violation.impact === 'critical')
    .map((violation) => `${violation.id}: ${violation.help}`);
}

beforeEach(() => {
  window.history.replaceState({}, '', '/');
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('axe baseline', () => {
  it('login page has zero critical violations', async () => {
    installFetch({ authenticated: false });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await screen.findByRole('heading', { name: 'Sign in' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('authenticated shell has zero critical violations', async () => {
    installFetch({ authenticated: true });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await screen.findByRole('heading', { name: 'Overview' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('live page with an active call has zero critical violations', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: true });
    installWebSocket();
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await screen.findByRole('heading', { name: 'Overview' });
    await user.click(screen.getByRole('link', { name: 'Live' }));
    expect(await screen.findByRole('heading', { name: 'Live calls' })).toBeInTheDocument();
    const socket = latestSocket();
    act(() => socket.open());
    act(() =>
      socket.emit({
        type: 'snapshot',
        calls: [
          sampleLiveCall({
            transcript: [
              { role: 'caller', text: 'Hello there', ts: '2026-12-23T10:00:01Z' },
              { role: 'assistant', text: 'How can I help?', ts: '2026-12-23T10:00:02Z' },
            ],
            total_cost_usd: 0.0012,
          }),
        ],
      }),
    );
    expect(await screen.findByText('Hello there')).toBeInTheDocument();
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('providers page with providers, routes and key health has zero critical violations', async () => {
    installProvidersFake();
    const { container } = render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });
    await screen.findByRole('table', { name: 'Key health' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('modes page with mode list and editor has zero critical violations', async () => {
    installModesFake();
    const { container } = render(<ModesPage />);
    await screen.findByRole('heading', { name: 'anonymous', level: 2 });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('calls page with call list and detail has zero critical violations', async () => {
    const user = userEvent.setup();
    installCallsFake();
    const { container } = render(<CallsPage />);
    await screen.findByRole('table', { name: 'Call history' });
    await user.click(screen.getByRole('button', { name: 'View call CALLER-A' }));
    await screen.findByRole('article', { name: 'Call detail' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('budgets page with spend bars and caps form has zero critical violations', async () => {
    installBudgetsFake();
    const { container } = render(<BudgetsPage />);
    await screen.findByRole('heading', { name: 'Current spend vs caps' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('health page with charts, breaker events and watchdog has zero critical violations', async () => {
    installHealthFake();
    const { container } = render(<HealthPage />);
    await screen.findByRole('heading', { name: 'Latency p50/p95' });
    await screen.findByRole('table', { name: 'Circuit breaker status' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('login error alert has zero critical violations', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: false, loginStatus: 401 });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await user.type(await screen.findByLabelText('Admin password'), 'wrong');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));
    await screen.findByRole('alert');
    expect(await criticalViolations(container)).toEqual([]);
  });
});
